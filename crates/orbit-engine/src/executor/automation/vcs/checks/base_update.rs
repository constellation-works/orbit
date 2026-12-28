//! Verifying a provider branch update that merged the base into the candidate.

use orbit_common::OrbitError;
use orbit_types::plugin::is_full_commit_id;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git;
use crate::executor::automation::vcs::git::{git_command_success, git_output};
use crate::executor::automation::vcs::pr::DeliveryPin;
use crate::executor::automation::vcs::pr::PrMergeState;
use crate::executor::automation::vcs::pr::PullRequestStatus;
use crate::executor::automation::vcs::pr::classify_pr_state;

/// Why verifying a pull request head against an accepted handoff failed.
#[derive(Debug, thiserror::Error)]
pub enum HandoffHeadVerificationError {
    /// The pull request head, merge commit, or lineage was read and proven
    /// not to be the accepted candidate plus clean base merges.
    #[error("provider base update refused: {0}")]
    Mismatch(String),
    /// Verification could not fetch or read the required Git or forge state.
    #[error("{0}")]
    Failed(#[from] OrbitError),
}

impl HandoffHeadVerificationError {
    fn detail(self) -> String {
        match self {
            Self::Mismatch(reason) => reason,
            Self::Failed(OrbitError::Execution(detail)) => detail,
            Self::Failed(error) => error.to_string(),
        }
    }
}

impl From<HandoffHeadVerificationError> for OrbitError {
    fn from(error: HandoffHeadVerificationError) -> Self {
        match error {
            HandoffHeadVerificationError::Mismatch(reason) => {
                OrbitError::InvalidInput(format!("provider base update refused: {reason}"))
            }
            HandoffHeadVerificationError::Failed(error) => error,
        }
    }
}

/// A pull request the forge reports merged, and the head its stopped
/// delivery published.
#[derive(Debug, Clone, Copy)]
pub struct MergedBaseRefresh<'a> {
    /// The exact head the delivery published and validated.
    pub published_head: &'a str,
    /// The head the pull request merged at.
    pub merged_head: &'a str,
    /// The pull request's source branch.
    pub source_branch: &'a str,
    /// The branch it merged into.
    pub landing_branch: &'a str,
    /// The pull request's number.
    pub pull_request: u64,
    /// The commit it merged as.
    pub merge_commit: &'a str,
}

fn wrap_read_error(context: String, error: OrbitError) -> OrbitError {
    match error {
        OrbitError::Execution(detail) => OrbitError::Execution(format!("{context}: {detail}")),
        OrbitError::ExecutionTimeout {
            timeout_ms,
            message,
        } => OrbitError::ExecutionTimeout {
            timeout_ms,
            message: format!("{context}: {message}"),
        },
        other => other,
    }
}

/// Check `git merge-base --is-ancestor`, distinguishing a proven non-ancestor
/// (exit 1) from a Git read error or timeout (any other exit status), which
/// names the unanswered `question`.
fn is_ancestor_checked(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    ancestor: &str,
    descendant: &str,
    question: &str,
) -> Result<bool, OrbitError> {
    let args = [
        "merge-base",
        "--is-ancestor",
        "--end-of-options",
        ancestor,
        descendant,
    ];
    let unanswered =
        |error| wrap_read_error(format!("provider base update refused: {question}"), error);
    let outcome = git::git_run(process_env, workspace, &args).map_err(unanswered)?;
    if outcome.timed_out {
        return Err(unanswered(git::git_timeout_error(
            workspace,
            &args,
            outcome.timeout_ms,
            &outcome.stderr,
        )));
    }
    if outcome.success {
        return Ok(true);
    }
    if outcome.exit_code == Some(1) {
        return Ok(false);
    }
    Err(unanswered(git::git_failure_error(
        workspace,
        &args,
        outcome.exit_code,
        &outcome.stderr,
    )))
}

/// Run `git merge-tree --write-tree`, distinguishing a merge conflict (exit 1,
/// proven mismatch) from a Git read error or timeout (any other exit status).
fn merge_tree_write_tree(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    left: &str,
    right: &str,
    conflict_context: &str,
) -> Result<String, HandoffHeadVerificationError> {
    let args = ["merge-tree", "--write-tree", left, right];
    let outcome = git::git_run(process_env, workspace, &args)?;
    if outcome.timed_out {
        return Err(HandoffHeadVerificationError::Failed(
            git::git_timeout_error(workspace, &args, outcome.timeout_ms, &outcome.stderr),
        ));
    }
    if outcome.success {
        return Ok(outcome.stdout.trim().to_string());
    }
    if outcome.exit_code == Some(1) {
        let stderr = outcome.stderr.trim();
        let detail = if stderr.is_empty() {
            outcome.stdout.trim()
        } else {
            stderr
        };
        let reason = if detail.is_empty() {
            conflict_context.to_string()
        } else {
            format!("{conflict_context}: {detail}")
        };
        return Err(HandoffHeadVerificationError::Mismatch(reason));
    }
    Err(HandoffHeadVerificationError::Failed(wrap_read_error(
        format!("provider base update refused: {conflict_context}"),
        git::git_failure_error(workspace, &args, outcome.exit_code, &outcome.stderr),
    )))
}

pub(super) fn contains(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    ancestor: &str,
    descendant: &str,
) -> bool {
    git::is_ancestor(process_env, workspace, ancestor, descendant).unwrap_or(false)
}

/// Whether `head` is a provider branch update of the validated `candidate`:
/// a first-parent chain of two-parent merges, each with a base commit the
/// landing ref contains and exactly the clean tree of its parents.
/// Any answer this cannot read is a refusal.
pub(in crate::executor::automation::vcs) fn verified_base_update(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    candidate: &str,
    head: &str,
    landing_ref: &str,
) -> Result<(), HandoffHeadVerificationError> {
    let mut current = head.to_string();
    while current != candidate {
        let parents = git_output(
            process_env,
            workspace,
            &["rev-list", "--parents", "-n", "1", &current],
        )
        .map_err(|error| {
            HandoffHeadVerificationError::Failed(wrap_read_error(
                format!("provider base update refused: head {current} cannot be read"),
                error,
            ))
        })?;
        let parents: Vec<&str> = parents.split_whitespace().skip(1).collect();
        let [previous, base_side] = parents.as_slice() else {
            return Err(HandoffHeadVerificationError::Mismatch(format!(
                "head {current} is not a two-parent base merge of candidate {candidate}"
            )));
        };
        if !is_ancestor_checked(
            process_env,
            workspace,
            base_side,
            landing_ref,
            &format!("base parent {base_side} cannot be verified on '{landing_ref}'"),
        )? {
            return Err(HandoffHeadVerificationError::Mismatch(format!(
                "head {current} merges {base_side}, which landing ref '{landing_ref}' does not contain"
            )));
        }
        let merged = merge_tree_write_tree(
            process_env,
            workspace,
            previous,
            base_side,
            &format!("head {previous} does not merge cleanly with {base_side}"),
        )?;
        let tree = git_output(
            process_env,
            workspace,
            &["rev-parse", &format!("{current}^{{tree}}")],
        )
        .map_err(|error| {
            HandoffHeadVerificationError::Failed(wrap_read_error(
                format!("provider base update refused: head {current} has no readable tree"),
                error,
            ))
        })?;
        if merged.lines().next().map(str::trim) != Some(tree.trim()) {
            return Err(HandoffHeadVerificationError::Mismatch(format!(
                "head {current} changes more than the merge of {previous} with {base_side}"
            )));
        }
        current = (*previous).to_string();
    }
    Ok(())
}

/// Verify that `head` is either `reviewed_head` itself or a first-parent chain
/// of conflict-free two-parent merge commits of `base_branch` onto
/// `reviewed_head`, with no conflict resolution or other edits.
///
/// Any commit after `reviewed_head` that is not a clean two-parent merge of a
/// commit contained in `base_branch` (including a regular edit commit, a
/// conflict resolution, or merging a non-base branch) is refused.
pub fn verify_refreshed_head_from_base(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    reviewed_head: &str,
    head: &str,
    base_branch: &str,
    head_branch: Option<&str>,
    pr_number: Option<u64>,
) -> Result<(), String> {
    if head == reviewed_head {
        return Ok(());
    }
    if !is_full_commit_id(reviewed_head) || !is_full_commit_id(head) {
        return Err("refreshed head verification requires exact commit SHAs".to_string());
    }
    let has_remote = git_command_success(process_env, workspace, &["remote", "get-url", "origin"])
        .unwrap_or(false);
    let landing_ref = if has_remote {
        git::fetch_remote_base(process_env, workspace, base_branch)
            .map_err(|error| format!("could not fetch base branch '{base_branch}': {error}"))?;
        format!("origin/{base_branch}")
    } else {
        base_branch.to_string()
    };
    if has_remote && !contains(process_env, workspace, head, head) {
        if let Some(branch) = head_branch.filter(|b| !b.trim().is_empty()) {
            let _ = git_command_success(
                process_env,
                workspace,
                &["fetch", "--no-tags", "--quiet", "origin", branch],
            );
        }
        if !contains(process_env, workspace, head, head)
            && let Some(number) = pr_number
        {
            let _ = git_command_success(
                process_env,
                workspace,
                &[
                    "fetch",
                    "--no-tags",
                    "--quiet",
                    "origin",
                    &format!("refs/pull/{number}/head"),
                ],
            );
        }
        if !contains(process_env, workspace, head, head) {
            let _ = git_command_success(
                process_env,
                workspace,
                &["fetch", "--no-tags", "--quiet", "origin", head],
            );
        }
    }
    if has_remote && !contains(process_env, workspace, reviewed_head, reviewed_head) {
        let _ = git_command_success(
            process_env,
            workspace,
            &["fetch", "--no-tags", "--quiet", "origin", reviewed_head],
        );
    }
    if git_output(
        process_env,
        workspace,
        &[
            "rev-parse",
            "--verify",
            &format!("{landing_ref}^{{commit}}"),
        ],
    )
    .is_err()
    {
        return Err(format!("base ref '{landing_ref}' cannot be resolved"));
    }
    if !contains(process_env, workspace, reviewed_head, head) {
        return Err(format!(
            "head {head} does not descend from reviewed head {reviewed_head}"
        ));
    }
    verified_base_update(process_env, workspace, reviewed_head, head, &landing_ref)
        .map_err(HandoffHeadVerificationError::detail)
}

/// Shared owner retry/landing proof for a provider base-only update. A cached
/// base never stands in for a successful fetch. Source and native evidence
/// continue to describe the original immutable accepted candidate.
pub(in crate::executor::automation::vcs) fn verify_published_base_update(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    candidate: &orbit_types::workflow::handoff::HandoffCandidate,
    status: &PullRequestStatus,
) -> Result<(), HandoffHeadVerificationError> {
    let mismatch = |reason: String| HandoffHeadVerificationError::Mismatch(reason);
    let read_failed = |reason: &str| {
        HandoffHeadVerificationError::Failed(OrbitError::Execution(format!(
            "provider base update refused: {reason}"
        )))
    };
    let orbit_types::workflow::handoff::HandoffDelivery::PullRequest { number } =
        candidate.delivery
    else {
        return Err(mismatch("published delivery required".into()));
    };
    DeliveryPin::pinned(
        &candidate.source_branch,
        &candidate.base_branch,
        &candidate.candidate.commit,
    )
    .ensure_candidate_identity(status, &number.to_string())?;
    if status.number != Some(number)
        || status.url.as_deref()
            != Some(&format!(
                "https://github.com/{}/pull/{number}",
                candidate.repository
            ))
    {
        return Err(mismatch("repository or PR changed".into()));
    }
    let head = status
        .head_sha
        .as_deref()
        .ok_or_else(|| read_failed("head unavailable"))?;
    if !is_full_commit_id(head) {
        return Err(mismatch(
            "provider head is not an exact commit identity".into(),
        ));
    }
    let remote = git_command_success(process_env, workspace, &["remote", "get-url", "origin"])?;
    let landing_ref = if remote {
        git::fetch_remote_base(process_env, workspace, &candidate.landing_branch)?;
        format!("origin/{}", candidate.landing_branch)
    } else {
        candidate.landing_branch.clone()
    };
    let accepted_base = &candidate.base.commit;
    if !is_ancestor_checked(
        process_env,
        workspace,
        accepted_base,
        &landing_ref,
        &format!("accepted base {accepted_base} cannot be verified on '{landing_ref}'"),
    )? {
        return Err(mismatch("landing base rewound or unrelated".into()));
    }
    if remote {
        fetch_provider_head(
            process_env,
            workspace,
            head,
            &candidate.source_branch,
            number,
        );
    }
    verified_base_update(
        process_env,
        workspace,
        &candidate.candidate.commit,
        head,
        &landing_ref,
    )?;
    if head != candidate.candidate.commit {
        let parents = git_output(
            process_env,
            workspace,
            &["rev-list", "--parents", "-n", "1", head],
        )?;
        let base_side = parents
            .split_whitespace()
            .nth(2)
            .ok_or_else(|| mismatch("base parent unavailable".into()))?;
        if !is_ancestor_checked(
            process_env,
            workspace,
            accepted_base,
            base_side,
            &format!(
                "base parent {base_side} cannot be verified to descend from accepted base \
                 {accepted_base}"
            ),
        )? || is_ancestor_checked(
            process_env,
            workspace,
            base_side,
            &candidate.candidate.commit,
            &format!(
                "base parent {base_side} cannot be verified to have advanced past candidate {}",
                candidate.candidate.commit
            ),
        )? {
            return Err(mismatch(
                "provider base parent is rewound, unrelated or has not advanced".into(),
            ));
        }
    }
    if matches!(classify_pr_state(status), PrMergeState::Merged) {
        let merge = status
            .merge_commit
            .as_deref()
            .ok_or_else(|| read_failed("merge commit unavailable"))?;
        if !is_full_commit_id(merge) {
            return Err(mismatch(
                "provider merge is not an exact commit identity".into(),
            ));
        }
        merge_delivers_head(process_env, workspace, merge, head, &landing_ref)?;
    } else if remote {
        let actual = git_output(
            process_env,
            workspace,
            &[
                "ls-remote",
                "--heads",
                "origin",
                &format!("refs/heads/{}", candidate.source_branch),
            ],
        )?;
        if actual.split_whitespace().next() != Some(head) {
            return Err(mismatch("remote/provider head lease changed".into()));
        }
    }
    Ok(())
}

/// Fetch a provider head the checkout cannot read yet: first its source
/// branch, then the pull request's retained ref. Fetch failures are not
/// answers; the caller's later reads refuse an object still missing.
/// Bring a merged pull request's commits into `workspace`: its base branch
/// and its head. A workspace with no `origin` already holds what it can.
pub(in crate::executor::automation::vcs) fn fetch_merged_pull(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    base_branch: &str,
    head: &str,
    head_branch: &str,
    number: u64,
) -> Result<(), OrbitError> {
    if git_command_success(process_env, workspace, &["remote", "get-url", "origin"])? {
        git::fetch_remote_base(process_env, workspace, base_branch)?;
        fetch_provider_head(process_env, workspace, head, head_branch, number);
    }
    Ok(())
}

fn fetch_provider_head(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    head: &str,
    source_branch: &str,
    number: u64,
) {
    if contains(process_env, workspace, head, head) {
        return;
    }
    let _ = git_command_success(
        process_env,
        workspace,
        &["fetch", "--no-tags", "--quiet", "origin", source_branch],
    );
    if !contains(process_env, workspace, head, head) {
        // GitHub retains this ref after deleting a merged source branch,
        // including when the landing branch received a squash commit.
        let _ = git_command_success(
            process_env,
            workspace,
            &[
                "fetch",
                "--no-tags",
                "--quiet",
                "origin",
                &format!("refs/pull/{number}/head"),
            ],
        );
    }
}

/// Whether the reported `merge` is on `landing_ref` and its tree is exactly
/// the clean merge of `head` into the merge's first parent, the landing
/// branch tip it merged onto. Returns that first parent.
fn merge_delivers_head(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    merge: &str,
    head: &str,
    landing_ref: &str,
) -> Result<String, HandoffHeadVerificationError> {
    if !is_ancestor_checked(
        process_env,
        workspace,
        merge,
        landing_ref,
        &format!("merge {merge} cannot be verified on '{landing_ref}'"),
    )? {
        return Err(HandoffHeadVerificationError::Mismatch(
            "reported merge is absent from the fetched landing base".into(),
        ));
    }
    let parents = git_output(
        process_env,
        workspace,
        &["rev-list", "--parents", "-n", "1", merge],
    )
    .map_err(|error| {
        HandoffHeadVerificationError::Failed(wrap_read_error(
            format!("provider base update refused: merge {merge} cannot be read"),
            error,
        ))
    })?;
    let parent = parents
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| HandoffHeadVerificationError::Mismatch("merge parent unavailable".into()))?
        .to_string();
    let clean = merge_tree_write_tree(
        process_env,
        workspace,
        head,
        &parent,
        &format!("head {head} does not merge cleanly onto {parent}"),
    )?;
    let tree = git_output(
        process_env,
        workspace,
        &["rev-parse", &format!("{merge}^{{tree}}")],
    )
    .map_err(|error| {
        HandoffHeadVerificationError::Failed(wrap_read_error(
            format!("provider base update refused: merge {merge} has no readable tree"),
            error,
        ))
    })?;
    if clean.lines().next().map(str::trim) != Some(tree.trim()) {
        return Err(HandoffHeadVerificationError::Mismatch(
            "reported merge tree does not deliver this provider head".into(),
        ));
    }
    Ok(parent)
}

/// Verify that a pull request merged at a head other than its published one
/// delivered only the published candidate plus target-branch commits: the
/// merged head reaches the published head through clean two-parent base
/// merges (the provider branch-update rule), each base side already on the landing
/// branch before this merge, and the merge commit's tree is exactly that
/// head merged onto the landing tip. Base sides are checked against the
/// merge's first parent, not the landing branch after it, so a commit that
/// reached the landing branch only through this merge never counts as base.
/// Any commit outside the candidate plus base, an unreadable object or an
/// unclean merge refuses.
pub fn verify_merged_base_refresh(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    refresh: &MergedBaseRefresh<'_>,
) -> Result<(), OrbitError> {
    let context = format!(
        "merged head {} is not the published head {} plus base merges",
        refresh.merged_head, refresh.published_head
    );
    let refuse = |reason: String| OrbitError::Execution(format!("{context}: {reason}"));
    let map_verification = |error: HandoffHeadVerificationError| match error {
        HandoffHeadVerificationError::Mismatch(reason) => refuse(reason),
        HandoffHeadVerificationError::Failed(error) => wrap_read_error(context.clone(), error),
    };
    for commit in [
        refresh.published_head,
        refresh.merged_head,
        refresh.merge_commit,
    ] {
        if !is_full_commit_id(commit) {
            return Err(refuse(format!("{commit} is not an exact commit identity")));
        }
    }
    let remote = git_command_success(process_env, workspace, &["remote", "get-url", "origin"])?;
    let landing_ref = if remote {
        git::fetch_remote_base(process_env, workspace, refresh.landing_branch)?;
        fetch_provider_head(
            process_env,
            workspace,
            refresh.merged_head,
            refresh.source_branch,
            refresh.pull_request,
        );
        format!("origin/{}", refresh.landing_branch)
    } else {
        refresh.landing_branch.to_string()
    };
    let onto = merge_delivers_head(
        process_env,
        workspace,
        refresh.merge_commit,
        refresh.merged_head,
        &landing_ref,
    )
    .map_err(&map_verification)?;
    verified_base_update(
        process_env,
        workspace,
        refresh.published_head,
        refresh.merged_head,
        &onto,
    )
    .map_err(map_verification)
}
