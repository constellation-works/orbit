//! Observing the candidate, its revisions and the landing ref, and adopting base updates.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{HandoffCandidate, HandoffDelivery};
use serde_json::{Value, json};
use std::path::Path;

use super::intent::LandingView;
use super::record::{hold_pr, stop, stop_pr};
use super::run::LandingPass;
use crate::context::RuntimeHostRunSettings;
use crate::context::{HandoffLandingContext, HostEnvironment, ReviewGate, VcsEnvironment};
use crate::executor::automation::vcs::candidate::claim::observe_accepted_revision;
use crate::executor::automation::vcs::checks::verify_published_base_update;
use crate::executor::automation::vcs::pr::answer::{
    PullRequestStatus, read_pr_status, read_pr_status_before,
};
use crate::executor::automation::vcs::pr::{DeliveryPin, PrMergeState, classify_pr_state};
use crate::executor::automation::vcs::worktree::{
    commit_at, is_contained_in, names_commit, refresh_from_origin,
};

/// What the forge's answer says about an earlier recorded delivery.
enum EarlierDelivery {
    MergedHere,
    /// Positively open, closed without a merge, or merged into another branch.
    NotMergedHere,
    Unread(&'static str),
}

/// Outcome of inspecting earlier recorded delivery pull requests without
/// recording a stop or mutating the forge.
pub(super) enum EarlierDeliveriesCheck {
    /// Every earlier recorded PR answered conclusively as not merged here.
    NoneMerged,
    /// An earlier recorded PR already merged into the landing branch.
    Merged {
        number: u64,
        status: Box<PullRequestStatus>,
    },
    /// An earlier recorded PR returned an inconclusive answer.
    Unread { number: u64, gap: &'static str },
}

/// Observe the candidate, recording a durable stop when it cannot be confirmed.
///
/// A rewritten candidate, an unreachable base or a landing branch that no
/// longer resolves are all the same answer: this owner will not land what it
/// cannot verify, and the evidence says why.
pub(super) fn observe_or_stop<H: ReviewGate + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    context: &LandingPass,
    status: Option<&PullRequestStatus>,
    view: &LandingView,
) -> Result<HandoffCandidate, OrbitError> {
    match observe_candidate(
        &host.run_settings().execution.delivery,
        context,
        status,
        view,
    ) {
        Ok(observed) => Ok(observed),
        Err(error) => Err(stop(host, context, &error.to_string())?),
    }
}

/// What this activity actually read about the candidate.
///
/// The candidate and base objects are resolved in the owner checkout and their
/// trees compared with the accepted identity, so a rewritten or re-pointed
/// commit cannot pass as the validated one. For a pull request the head and
/// base branch names come from the provider's own answer; `landing_branch` is
/// confirmed to resolve as a ref here. `repository` is the provider's
/// `owner/name` when a pull request is involved, and is carried from the
/// accepted candidate for a checkout with no remote.
pub(super) fn observe_candidate(
    process_env: &dyn VcsEnvironment,
    context: &HandoffLandingContext,
    status: Option<&PullRequestStatus>,
    view: &LandingView,
) -> Result<HandoffCandidate, OrbitError> {
    let candidate = &context.candidate;
    let workspace = &context.workspace_path;
    let observed_candidate =
        observe_revision(process_env, workspace, &candidate.candidate, "candidate")?;
    let observed_base = observe_revision(process_env, workspace, &candidate.base, "base")?;
    let landing = resolve_landing_ref(
        process_env,
        workspace,
        &candidate.landing_branch,
        &candidate.delivery,
    )?;
    // The validated base must still be reachable from the branch this lands on;
    // a rewritten history is not the base the evidence was produced against.
    if !matches!(candidate.delivery, HandoffDelivery::AlreadyLanded { .. })
        && !is_contained_in(process_env, workspace, &observed_base.commit, &landing)?
    {
        return Err(OrbitError::Execution(format!(
            "handoff_land: validated base {} is no longer reachable from landing ref \
             '{landing}'{}",
            observed_base.commit,
            view.clause()
        )));
    }
    let (source_branch, base_branch) = match status {
        Some(status) => (
            status.head_branch.clone().ok_or_else(|| {
                OrbitError::Execution(
                    "handoff_land: pull request did not report its head branch".to_string(),
                )
            })?,
            status.base_branch.clone().ok_or_else(|| {
                OrbitError::Execution(
                    "handoff_land: pull request did not report its base branch".to_string(),
                )
            })?,
        ),
        None => (
            candidate.source_branch.clone(),
            candidate.base_branch.clone(),
        ),
    };
    Ok(HandoffCandidate {
        repository: candidate.repository.clone(),
        source_branch,
        base_branch,
        landing_branch: candidate.landing_branch.clone(),
        candidate: observed_candidate,
        base: observed_base,
        delivery: candidate.delivery.clone(),
    })
}

/// Resolve one accepted revision in the owner checkout.
///
/// The rule itself is shared with handoff acceptance [ORB-12500], so the
/// owner cannot read a candidate one way when it accepts the work and a
/// different way when it lands it.
fn observe_revision(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    accepted: &SourceRevision,
    label: &str,
) -> Result<SourceRevision, OrbitError> {
    observe_accepted_revision(process_env, workspace, accepted, label, "handoff_land")
}

/// The ref a delivery actually lands on: `origin/<branch>` for published work
/// when the checkout has one, the local branch for an owner-local candidate. A
/// landing branch that resolves to neither cannot be verified.
pub(super) fn resolve_landing_ref(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    landing_branch: &str,
    delivery: &HandoffDelivery,
) -> Result<String, OrbitError> {
    // Owner-local delivery has no remote to land on: its target is the local
    // branch, and checking `origin/` would read a ref the merge never moves.
    let refs = match delivery {
        HandoffDelivery::LocalCandidate => vec![landing_branch.to_string()],
        _ => vec![
            format!("origin/{landing_branch}"),
            landing_branch.to_string(),
        ],
    };
    for candidate in refs {
        if names_commit(process_env, workspace, &candidate)? {
            return Ok(candidate);
        }
    }
    Err(OrbitError::Execution(format!(
        "handoff_land: landing branch '{landing_branch}' does not resolve in the owner checkout"
    )))
}

/// [ORB-15956] Pin the pull request's reported head instead of the accepted
/// candidate when it is a verified provider branch update of that candidate.
/// Returns the adopted head. Any other head is left to the pin to refuse.
///
/// The provider merges the base as it is when the update runs, which can be
/// past the landing ref this attempt fetched, so a published landing ref is
/// fetched again before a head not yet adopted is verified against it. A
/// fetch that fails refuses the head, even if the initial refresh failed and
/// the head and base are cached [ORB-15976]. Without `origin`, verification
/// intentionally uses the owner's local landing branch.
pub(super) fn adopt_base_update(
    process_env: &dyn VcsEnvironment,
    pin: &mut DeliveryPin,
    context: &HandoffLandingContext,
    status: &PullRequestStatus,
) -> Option<String> {
    let candidate = &context.candidate;
    let head = status.head_sha.as_deref()?;
    if head == candidate.candidate.commit
        || status.head_branch.as_deref() != Some(candidate.source_branch.as_str())
    {
        return None;
    }
    if pin.candidate_sha() == Some(head) {
        return Some(head.to_string());
    }
    match verify_published_base_update(process_env, &context.workspace_path, candidate, status) {
        Ok(()) => {
            if pin.candidate_sha() != Some(head) {
                pin.adopt_refreshed_candidate(Some(head));
            }
            Some(head.to_string())
        }
        Err(refusal) => {
            tracing::warn!(
                head,
                %refusal,
                "handoff_land: the pull request's head is not a verified base update of the \
                 candidate"
            );
            None
        }
    }
}

/// The landing branch's current commit in the owner checkout, refreshed from
/// `origin` when the landing reads published delivery.
pub(super) fn landing_tip(
    process_env: &dyn VcsEnvironment,
    context: &HandoffLandingContext,
    view: &LandingView,
) -> Option<String> {
    let candidate = &context.candidate;
    if view.refreshed {
        let _ = refresh_from_origin(
            process_env,
            &context.workspace_path,
            &candidate.landing_branch,
        );
    }
    let landing = resolve_landing_ref(
        process_env,
        &context.workspace_path,
        &candidate.landing_branch,
        &candidate.delivery,
    )
    .ok()?;
    commit_at(process_env, &context.workspace_path, &landing).ok()
}

pub(super) fn pin_for(candidate: &HandoffCandidate) -> DeliveryPin {
    DeliveryPin::pinned(
        &candidate.source_branch,
        &candidate.base_branch,
        &candidate.candidate.commit,
    )
}

fn earlier_delivery(
    status: &PullRequestStatus,
    number: u64,
    expected_url: Option<&str>,
    landing_branch: &str,
) -> EarlierDelivery {
    if status.number != Some(number)
        || expected_url.is_some_and(|expected| {
            status
                .url
                .as_deref()
                .is_some_and(|url| !url.eq_ignore_ascii_case(expected))
        })
    {
        return EarlierDelivery::Unread("the answer names another pull request");
    }
    let open = status
        .state
        .as_deref()
        .is_some_and(|state| state.eq_ignore_ascii_case("OPEN"));
    match (classify_pr_state(status), status.base_branch.as_deref()) {
        (PrMergeState::Merged, None) => {
            EarlierDelivery::Unread("it is merged, but the answer names no base branch")
        }
        (PrMergeState::Merged, Some(base)) if base == landing_branch => EarlierDelivery::MergedHere,
        (PrMergeState::Merged, Some(_)) | (PrMergeState::Closed, _) => {
            EarlierDelivery::NotMergedHere
        }
        (PrMergeState::Contradictory(_), _) => {
            EarlierDelivery::Unread("the answer contradicts itself about a merge")
        }
        _ if open => EarlierDelivery::NotMergedHere,
        _ => EarlierDelivery::Unread("the answer carries no known state"),
    }
}

/// Inspect earlier recorded delivery pull requests in reverse order, skipping
/// `current_pr`, without recording a stop or mutating the forge.
pub(super) fn check_earlier_delivered_prs<H: HostEnvironment + ?Sized>(
    host: &H,
    context: &HandoffLandingContext,
    deadline_ms: Option<u64>,
) -> Result<EarlierDeliveriesCheck, OrbitError> {
    if context.earlier_recorded_pull_requests.is_empty() {
        return Ok(EarlierDeliveriesCheck::NoneMerged);
    }
    let current_pr = match context.candidate.delivery {
        HandoffDelivery::PullRequest { number } => Some(number),
        _ => None,
    };
    let landing_branch = context.candidate.landing_branch.as_str();
    let expected_repo_prefix = (!context.candidate.repository.is_empty())
        .then(|| format!("https://github.com/{}/pull/", context.candidate.repository));
    for &prior_pr in context.earlier_recorded_pull_requests.iter().rev() {
        if Some(prior_pr) == current_pr {
            continue;
        }
        let selector = prior_pr.to_string();
        let status = match deadline_ms {
            Some(deadline) => {
                read_pr_status_before(host, &context.workspace_path, &selector, deadline)?
            }
            None => read_pr_status(host, &context.workspace_path, &selector)?,
        };
        let expected_url = expected_repo_prefix
            .as_ref()
            .map(|prefix| format!("{prefix}{prior_pr}"));
        match earlier_delivery(&status, prior_pr, expected_url.as_deref(), landing_branch) {
            EarlierDelivery::MergedHere => {
                return Ok(EarlierDeliveriesCheck::Merged {
                    number: prior_pr,
                    status: Box::new(status),
                });
            }
            EarlierDelivery::NotMergedHere => continue,
            EarlierDelivery::Unread(gap) => {
                return Ok(EarlierDeliveriesCheck::Unread {
                    number: prior_pr,
                    gap,
                });
            }
        }
    }
    Ok(EarlierDeliveriesCheck::NoneMerged)
}

/// Refuse to land when an earlier recorded delivery pull request of this task
/// has already merged into `candidate.landing_branch`.
///
/// Open, closed-without-merge, and merged-into-another-branch pull requests do
/// not stop landing. When one has already merged into the landing branch, this
/// records a non-repairable stop naming that pull request and the operator's
/// next step before any merge or branch mutation runs. An answer that leaves
/// open which of these holds puts the landing off, to be read again.
pub(super) fn ensure_no_earlier_merged_pr<H: ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    context: &LandingPass,
    diagnostic: &Value,
    deadline_ms: Option<u64>,
) -> Result<(), OrbitError> {
    let current_pr = match context.candidate.delivery {
        HandoffDelivery::PullRequest { number } => Some(number),
        _ => None,
    };
    let landing_branch = context.candidate.landing_branch.as_str();
    let (prior_pr, status) = match check_earlier_delivered_prs(host, context, deadline_ms)? {
        EarlierDeliveriesCheck::NoneMerged => return Ok(()),
        EarlierDeliveriesCheck::Unread {
            number: prior_pr,
            gap,
        } => {
            let reason = format!(
                "earlier recorded delivery pull request #{prior_pr} could not be read \
                 conclusively ({gap}), so nothing was landed: it may already deliver this \
                 task"
            );
            let mut observation = diagnostic.clone();
            if let Some(map) = observation.as_object_mut() {
                map.insert(
                    "earlier_delivery_unread".to_string(),
                    json!({"number": prior_pr, "gap": gap}),
                );
            }
            return Err(hold_pr(
                host,
                context,
                &observation,
                false,
                DeliveryRefusal::ForgeObservationUnavailable,
                &reason,
            )?);
        }
        EarlierDeliveriesCheck::Merged { number, status } => (number, status),
    };
    let merge_commit_clause = status
        .merge_commit
        .as_deref()
        .map(|sha| format!(" as {sha}"))
        .unwrap_or_default();
    let reason = match current_pr {
        Some(number) => format!(
            "earlier recorded delivery pull request #{prior_pr} already merged into \
             {landing_branch}{merge_commit_clause}, so pull request #{number} was not \
             landed; inspect #{prior_pr} and #{number}, close #{number} if superseded, \
             and recover the claim with `orbit task recover-claim {} --phase handed_off \
             --status done --reason <reason> --request <key>` (or `--status blocked` to \
             follow up)",
            context.claim_id
        ),
        None => format!(
            "earlier recorded delivery pull request #{prior_pr} already merged into \
             {landing_branch}{merge_commit_clause}, so this handoff was not landed; \
             inspect #{prior_pr} and recover the claim with `orbit task recover-claim {} \
             --phase handed_off --status done --reason <reason> --request <key>` (or \
             `--status blocked` to follow up)",
            context.claim_id
        ),
    };
    let mut observation = diagnostic.clone();
    if let Some(map) = observation.as_object_mut() {
        map.insert(
            "earlier_merged_pull_request".to_string(),
            json!({
                "number": prior_pr,
                "base_branch": landing_branch,
                "head_sha": status.head_sha,
                "merge_commit": status.merge_commit,
            }),
        );
    }
    Err(stop_pr(host, context, &observation, false, &reason)?)
}
