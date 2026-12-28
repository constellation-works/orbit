use orbit_common::OrbitError;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{AcceptedHandoff, HandoffCandidate, HandoffDelivery};
use std::path::Path;

use super::input::refused;
use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::vcs::git::revision;
use crate::executor::automation::vcs::git::{git_output, git_success, slug};
use crate::executor::automation::vcs::pr::{
    DeliveryPin, PrMergeState, PullRequestStatus, classify_pr_state, read_pr_status,
};
use crate::executor::automation::vcs::{checks, git};

/// Resolve one accepted revision in the *owner's* checkout, fetching it first
/// when the object only exists on the remote [ORB-12500].
///
/// The tree comparison is what makes this an observation rather than a
/// restatement: a commit id the owner can read but whose tree disagrees with
/// the accepted identity is not the object the evidence was produced against.
/// Both owner-side consumers — handoff acceptance here and the landing
/// attempt — resolve accepted revisions through this one rule.
pub(in crate::executor::automation::vcs) fn observe_accepted_revision(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    accepted: &SourceRevision,
    label: &str,
    context: &str,
) -> Result<SourceRevision, OrbitError> {
    let observed = read_accepted_revision(process_env, workspace_path, accepted, label, context)?;
    match tree_difference(&observed, accepted, label, context) {
        Some(difference) => Err(OrbitError::Execution(difference)),
        None => Ok(observed),
    }
}

/// Read one accepted revision's commit and tree from the owner's checkout.
fn read_accepted_revision(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    accepted: &SourceRevision,
    label: &str,
    context: &str,
) -> Result<SourceRevision, OrbitError> {
    if revision(process_env, workspace_path, &accepted.commit).is_err() {
        let _ = git_success(
            process_env,
            workspace_path,
            &[
                "fetch",
                "--quiet",
                "--end-of-options",
                "origin",
                &accepted.commit,
            ],
        );
    }
    revision(process_env, workspace_path, &accepted.commit).map_err(|error| {
        let detail = match error {
            OrbitError::Execution(detail) => detail,
            other => other.to_string(),
        };
        OrbitError::Execution(format!(
            "{context}: {label} commit {} is not readable in the owner checkout: {detail}",
            accepted.commit
        ))
    })
}

/// How a commit that was read disagrees with the accepted handoff's tree.
fn tree_difference(
    observed: &SourceRevision,
    accepted: &SourceRevision,
    label: &str,
    context: &str,
) -> Option<String> {
    (observed.tree != accepted.tree).then(|| {
        format!(
            "{context}: {label} commit {} has tree {} but the accepted handoff recorded {}",
            accepted.commit, observed.tree, accepted.tree
        )
    })
}

/// The owner's independent observation of a *published* candidate [ORB-12500].
///
/// A follower's word that it opened a pull request is not evidence that one
/// exists, points at the candidate it validated, or belongs to this
/// repository. This is the owner reading all three for itself before its claim
/// journal is allowed to promote anything:
///
/// 1. **The provider names the delivery.** The pull request's head branch,
///    base branch and head commit are read from the provider and pinned
///    against the submitted candidate, so a branch repointed after the handoff
///    was written is a refusal rather than an acceptance of stale identity.
/// 2. **A closed or self-contradictory pull request delivers nothing.** A
///    merged one is observable: the external write already happened and
///    refusing it here would only strand the settlement — completion still
///    requires separately recorded authority.
/// 3. **The objects are resolved in the owner's own checkout**, with the same
///    tree-identity and ancestry rules the executor applied, so the owner is
///    never quoting the worker's arithmetic back to itself.
///
/// `landing_branch` is the one field carried from the submitted candidate: it
/// is owner-resolved ship configuration captured at admission, not anything a
/// pull request reports.
pub fn observe_published_candidate<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    submitted: &HandoffCandidate,
) -> Result<HandoffCandidate, OrbitError> {
    observe_published(host, workspace_path, submitted, false)
}

/// Re-observe an already accepted handoff for an authorized owner retry.
/// The runtime supplies its immutable stored acceptance, never tool input.
/// A different head requires the same fresh clean-base proof landing uses;
/// the returned observation and every certificate remain on the accepted SHA.
pub fn observe_accepted_published_handoff<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    accepted: &AcceptedHandoff,
) -> Result<HandoffCandidate, OrbitError> {
    observe_published(host, workspace_path, &accepted.handoff.candidate, true)
}

/// Verify the forge's current head and, when merged, delivery tree for an
/// immutable accepted candidate. Clean first-parent base updates are allowed;
/// source edits, a stale landing ref and unreadable objects refuse settlement.
pub fn verify_handoff_pull_request_head(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    candidate: &HandoffCandidate,
    status: &PullRequestStatus,
) -> Result<(), checks::HandoffHeadVerificationError> {
    // Delivery callers of the base-update proof keep its typed delivery
    // refusal, so a proven difference is classified here.
    let pin = DeliveryPin::pinned(
        &candidate.source_branch,
        &candidate.base_branch,
        &candidate.candidate.commit,
    );
    if let Some(difference) = pin.reported_branch_difference(status) {
        return Err(checks::HandoffHeadVerificationError::Mismatch(difference));
    }
    checks::verify_published_base_update(process_env, workspace, candidate, status)?;
    for (accepted, label) in [
        (&candidate.candidate, "candidate"),
        (&candidate.base, "base"),
    ] {
        let context = "handoff verification";
        let observed = read_accepted_revision(process_env, workspace, accepted, label, context)?;
        if let Some(difference) = tree_difference(&observed, accepted, label, context) {
            return Err(checks::HandoffHeadVerificationError::Mismatch(difference));
        }
    }
    Ok(())
}

fn observe_published<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    submitted: &HandoffCandidate,
    accepted: bool,
) -> Result<HandoffCandidate, OrbitError> {
    let HandoffDelivery::PullRequest { number } = submitted.delivery else {
        return Err(refused(
            "owner observation of a published candidate requires a pull-request delivery",
        ));
    };
    let pr_number = number.to_string();
    let status = read_pr_status(host, workspace_path, &pr_number)?;

    match classify_pr_state(&status) {
        PrMergeState::Closed => {
            return Err(refused(format!(
                "pull request #{pr_number} was closed without merging; it delivers no \
                 candidate for this handoff"
            )));
        }
        PrMergeState::Contradictory(reason) => {
            return Err(refused(format!(
                "pull request #{pr_number} reports a contradictory merge state ({reason}); \
                 the owner accepts a delivery it can read unambiguously"
            )));
        }
        // Merged, mergeable, blocked, conflicted and pending all describe a
        // live delivery. Whether it may *land* is the landing attempt's
        // question, asked again against authority this acceptance does not
        // grant.
        PrMergeState::Merged
        | PrMergeState::Blocked(_)
        | PrMergeState::Conflict
        | PrMergeState::Mergeable
        | PrMergeState::Pending => {}
    }

    let mut pin = DeliveryPin::pinned(
        &submitted.source_branch,
        &submitted.base_branch,
        &submitted.candidate.commit,
    );
    if accepted && status.head_sha.as_deref() != Some(&submitted.candidate.commit) {
        checks::verify_published_base_update(
            &host.run_settings().execution.delivery,
            workspace_path,
            submitted,
            &status,
        )?;
        pin.adopt_refreshed_candidate(status.head_sha.as_deref());
    }
    pin.ensure_pinned_candidate(&status, &pr_number)?;

    // `gh` resolves a bare PR number against the *checkout's* own remote, so
    // the delivery is already scoped to this repository. Comparing the URL it
    // reports is still worth doing when the owner's origin is a provider
    // remote whose slug is comparable: that catches a handoff pointing at a
    // fork's pull request.
    let origin_url = git_output(
        &host.run_settings().execution.delivery,
        workspace_path,
        &["remote", "get-url", "origin"],
    )
    .ok();
    let repository = origin_url
        .as_deref()
        .and_then(slug)
        .unwrap_or_else(|| submitted.repository.clone());
    if origin_url
        .as_deref()
        .is_some_and(|url| url.contains("github.com"))
        && let Some(published) = published_repository(&status)
        && published != repository
    {
        return Err(refused(format!(
            "pull request #{pr_number} belongs to repository '{published}', not this \
             owner's '{repository}'"
        )));
    }

    let context = format!("handoff acceptance for pull request #{pr_number}");
    let candidate = observe_accepted_revision(
        &host.run_settings().execution.delivery,
        workspace_path,
        &submitted.candidate,
        "candidate",
        &context,
    )?;
    let base = observe_accepted_revision(
        &host.run_settings().execution.delivery,
        workspace_path,
        &submitted.base,
        "base",
        &context,
    )?;
    if !git::is_ancestor(
        &host.run_settings().execution.delivery,
        workspace_path,
        &base.commit,
        &candidate.commit,
    )? {
        return Err(refused(format!(
            "{context}: candidate '{}' does not descend from validated base '{}' in \
             the owner checkout",
            candidate.commit, base.commit
        )));
    }

    Ok(HandoffCandidate {
        repository,
        source_branch: status.head_branch.clone().ok_or_else(|| {
            refused(format!(
                "pull request #{pr_number} did not report its head branch"
            ))
        })?,
        base_branch: status.base_branch.clone().ok_or_else(|| {
            refused(format!(
                "pull request #{pr_number} did not report its base branch"
            ))
        })?,
        landing_branch: submitted.landing_branch.clone(),
        candidate,
        base,
        delivery: submitted.delivery.clone(),
    })
}

/// The repository a pull request URL names, when the provider reported one.
fn published_repository(status: &PullRequestStatus) -> Option<String> {
    let url = status.url.as_deref()?;
    let trimmed = url.trim_end_matches('/');
    let (repository, _) = trimmed.rsplit_once("/pull/")?;
    slug(repository)
}
