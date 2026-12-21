use orbit_common::OrbitError;
use orbit_types::workflow::TRANSIENT_FAILURE_MARKER;
use orbit_types::workflow::handoff::{HandoffCandidate, HandoffDelivery};
use serde_json::Value;
use std::path::Path;

use super::delivery;
use super::delivery::repository;
use super::input::refused;
use crate::context::{ClaimExecutionContext, HostEnvironment, VcsEnvironment};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::require_clean_checkout;
use crate::executor::automation::vcs::git::revision;
use crate::executor::automation::vcs::git::{
    BaseSyncMode, GitTimeoutBudget, GitTimeoutBudgetGuard, git_command_success, git_output,
    normalize_base_branch, resolve_worktree_start_point,
};

/// The checkout and branches one candidate observation reads.
pub struct CandidateCheckout<'a> {
    /// The checkout holding the candidate.
    pub workspace_path: &'a Path,
    /// The candidate branch; `None` reads the checkout's current branch.
    pub source: Option<&'a str>,
    /// The base branch the candidate was synchronized onto.
    pub base_branch: &'a str,
    /// The branch the candidate lands on.
    pub landing_branch: &'a str,
    /// How the candidate is delivered.
    pub delivery: HandoffDelivery,
    /// The repository recorded when the checkout names no remote.
    pub fallback_repository: &'a str,
    /// The run's sync mode, `local` or `remote`.
    pub base_sync: BaseSyncMode,
}

/// Observe a candidate and the base it sits on, in one checkout.
///
/// This is the single observation rule. The executor runs it on its own
/// worktree to build the handoff; the owner runs it again on its checkout to
/// decide whether the handoff describes anything real. Because both sides
/// derive the same fields the same way, an owner that disagrees is reporting a
/// genuine difference rather than a second implementation's quirk.
///
/// `source` names the branch to read, or `None` for whatever is checked out.
/// `fallback_repository` is used when the checkout has no remote to name.
/// `base_sync` is the run's sync mode (`local` or `remote`): the base *ref*
/// is resolved through `resolve_worktree_start_point`, the same mapping
/// every other step of the claimed pipeline uses, so a remote-sync claim
/// still fetches `origin/<base>` rather than a lagging local
/// `refs/heads/<base>`. The recorded base is then the merge-base of the
/// candidate and that ref — the tip the candidate sits on — not the live
/// fetched tip. A later advance of `origin/<base>` is therefore not a
/// refusal of a candidate that was synchronized onto the earlier SHA. A
/// NoDiff candidate must be that merge-base: it is contained in the base ref
/// and carries no commits of its own [ORB-15074].
/// If a remote fetch exhausts its transport retries, a delivered candidate
/// may use the cached remote ref when its merge-base still resolves. Missing
/// or unrelated cached refs preserve the transient fetch failure. Refusals
/// and NoDiff observations always require a successful fetch.
pub fn observe_candidate(
    process_env: &dyn VcsEnvironment,
    checkout: CandidateCheckout<'_>,
) -> Result<HandoffCandidate, OrbitError> {
    let CandidateCheckout {
        workspace_path,
        source,
        base_branch,
        landing_branch,
        delivery,
        fallback_repository,
        base_sync,
    } = checkout;
    let source_branch = match source {
        Some(branch) => branch.to_string(),
        None => git_output(
            process_env,
            workspace_path,
            &["rev-parse", "--abbrev-ref", "HEAD"],
        )?,
    };
    if source_branch.trim().is_empty() || source_branch == "HEAD" {
        // A detached HEAD has no name the owner could resolve in its own
        // checkout, so the handoff would pin a branch that means something
        // different on each side.
        return Err(refused(
            "a claimed candidate must sit on a named branch; this checkout has a detached HEAD",
        ));
    }
    let candidate = revision(process_env, workspace_path, &source_branch)?;
    let base_ref = match resolve_worktree_start_point(
        process_env,
        workspace_path,
        base_branch,
        base_sync,
    ) {
        Ok(base_ref) => base_ref,
        Err(error)
            if base_sync == BaseSyncMode::Remote
                && !matches!(delivery, HandoffDelivery::NoDiff { .. })
                && matches!(
                    &error,
                    OrbitError::Execution(message) | OrbitError::ExecutionTimeout { message, .. }
                        if message.starts_with(TRANSIENT_FAILURE_MARKER)
                ) =>
        {
            let cached = format!("origin/{}", normalize_base_branch(base_branch)?);
            if !git_command_success(
                process_env,
                workspace_path,
                &["merge-base", &candidate.commit, &cached],
            )
            .unwrap_or(false)
            {
                return Err(error);
            }
            tracing::warn!(
                base_ref = cached,
                %error,
                "observing claimed candidate against cached remote base"
            );
            cached
        }
        Err(error) => return Err(error),
    };
    let tip = revision(process_env, workspace_path, &base_ref)?;
    // Same rule as `synchronized_base`: the candidate is judged against the
    // merge-base it sits on, not against a tip that can move under a fetch.
    if !git_command_success(
        process_env,
        workspace_path,
        &["merge-base", &candidate.commit, &base_ref],
    )? {
        return Err(refused(format!(
            "candidate '{}' does not descend from validated base '{}'",
            candidate.commit, tip.commit
        )));
    }
    let merge_base = git_output(
        process_env,
        workspace_path,
        &["merge-base", &candidate.commit, &base_ref],
    )?;
    let base = revision(process_env, workspace_path, &merge_base)?;
    if let HandoffDelivery::NoDiff { .. } = delivery {
        // [ORB-15074] A clean base is the base the run synchronized onto, which
        // the tip may since have passed; a commit beyond it is a change.
        if candidate != base {
            return Err(refused(format!(
                "a NoDiff handoff must be the base it was synchronized onto; candidate '{}' \
                 carries commits beyond base '{}'",
                candidate.commit, base.commit
            )));
        }
    } else if base.commit == candidate.commit {
        return Err(refused(
            "the candidate is the base itself; a claimed leaf hands off delivered work, and \
             no-diff delivery is not part of this route",
        ));
    }
    let ancestor = crate::executor::automation::vcs::git::is_ancestor(
        process_env,
        workspace_path,
        &base.commit,
        &candidate.commit,
    )?;
    if !ancestor {
        return Err(refused(format!(
            "candidate '{}' does not descend from validated base '{}'",
            candidate.commit, base.commit
        )));
    }
    let landing_branch = if landing_branch.trim().is_empty() {
        base_branch
    } else {
        landing_branch
    };
    Ok(HandoffCandidate {
        repository: repository(process_env, workspace_path, fallback_repository),
        source_branch,
        base_branch: base_branch.to_string(),
        landing_branch: landing_branch.to_string(),
        candidate,
        base,
        delivery,
    })
}

/// The executor's own observation: whatever is checked out, against the base
/// this claim was synchronized onto. A `base_sha` carried from `sync_base`
/// must be contained in the candidate (an ancestor), never compared to the
/// live `origin/<base>` tip: a later advance of that tip is not a refusal.
/// A NoDiff candidate must be that `base_sha` itself.
pub(super) fn observe(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    context: &ClaimExecutionContext,
    input: &Value,
) -> Result<HandoffCandidate, OrbitError> {
    observe_with(
        process_env,
        workspace_path,
        context,
        input,
        delivery(context, input)?,
    )
}

/// [`observe`] with an explicit delivery.
pub(super) fn observe_with(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    context: &ClaimExecutionContext,
    input: &Value,
    delivery: HandoffDelivery,
) -> Result<HandoffCandidate, OrbitError> {
    let _timeout_budget = GitTimeoutBudgetGuard::install(GitTimeoutBudget::from_input(input)?);
    let candidate = observe_candidate(
        process_env,
        CandidateCheckout {
            workspace_path,
            source: None,
            base_branch: &context.base_branch,
            landing_branch: &context.landing_branch,
            delivery,
            fallback_repository: &context.workspace_id,
            base_sync: claimed_base_sync(context, input)?,
        },
    )?;
    if let Some(declared) = input_string_field(input, "base_sha") {
        let contains_declared = crate::executor::automation::vcs::git::is_ancestor(
            process_env,
            workspace_path,
            &declared,
            &candidate.candidate.commit,
        )?;
        if !contains_declared {
            return Err(refused(format!(
                "candidate '{}' does not descend from validated base '{declared}'",
                candidate.candidate.commit
            )));
        }
        if matches!(candidate.delivery, HandoffDelivery::NoDiff { .. })
            && revision(process_env, workspace_path, &declared)?.commit
                != candidate.candidate.commit
        {
            return Err(refused(format!(
                "a NoDiff handoff must be the base it was synchronized onto; candidate '{}' \
                 is not synchronized base '{declared}'",
                candidate.candidate.commit
            )));
        }
    }
    Ok(candidate)
}

/// The claimed candidate must still be the clean checkout it was observed as.
pub(super) fn require_clean_candidate(
    host: &(impl HostEnvironment + ?Sized),
    workspace_path: &Path,
    candidate: &HandoffCandidate,
) -> Result<(), OrbitError> {
    require_clean_checkout(
        host,
        workspace_path,
        &candidate.source_branch,
        &candidate.candidate.commit,
        "the claimed candidate",
    )
}

/// The run's sync mode, which every other claimed-leaf step already honors.
///
/// An explicit `base_sync` on the activity input wins. When it is absent, ship
/// mode is the durable proxy the admission transaction used to pin the run
/// (`local` → local ref, `pr` → `origin/<base>`). That fallback is required:
/// `base_sync_mode_from_input` treats a missing field as remote, which would
/// send the owner-local route looking for an origin it does not have.
pub(super) fn claimed_base_sync(
    context: &ClaimExecutionContext,
    input: &Value,
) -> Result<BaseSyncMode, OrbitError> {
    if input.get("base_sync").and_then(Value::as_str).is_some() {
        return BaseSyncMode::from_input(input);
    }
    match context.ship_mode.as_str() {
        "local" => Ok(BaseSyncMode::Local),
        "pr" => Ok(BaseSyncMode::Remote),
        other => Err(refused(format!(
            "claimed leaf ship mode '{other}' has no base sync mode"
        ))),
    }
}
