//! Which heads a CI evidence snapshot scans, and which red-run branches are
//! retired or unverified on origin.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_types::workflow::{CiErrorOperation, CiErrorStage};
use orbit_types::workflow::{CiEvidenceError, CiEvidenceHead};
use serde_json::Value;

use super::collect::{Bounds, push_retryable_error};
use super::optional_input_string;
use super::partition::{is_dependabot_update, run_branch, run_is_completed, run_is_unsuccessful};
use super::query::{CiQueries, RemoteBranchHeads};

/// One closed-PR page is enough: it only has to reach back as far as the
/// repository-wide run listing does, which is the newest 100 runs.
const MAX_CLOSED_PULL_REQUESTS: u64 = 100;

/// Which of the workspace's heads a run belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RefKind {
    Integration,
    Release,
    PullRequest,
}

impl RefKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Integration => "integration",
            Self::Release => "release",
            Self::PullRequest => "pull_request",
        }
    }
}

/// One head to scan, with the SHA it currently points at.
pub(super) struct ScannedRef {
    pub(super) kind: RefKind,
    pub(super) branch: String,
    pub(super) head_sha: Option<String>,
    pub(super) pr_number: Option<Value>,
    pub(super) pr_url: Option<Value>,
}

pub(super) struct CandidateProbeResults {
    pub(super) retired: std::collections::BTreeSet<String>,
    /// Branches still on origin whose pull request was closed or merged at
    /// the branch's current head, mapped to that pull request.
    pub(super) closed: std::collections::BTreeMap<String, Value>,
    pub(super) unverified: std::collections::BTreeMap<String, (CiErrorOperation, String)>,
}

/// Work out which heads to scan.
///
/// The integration branch comes from the run's own base branch — the branch
/// this workspace actually ships onto — and the release branch from what
/// GitHub reports as the repository default. Neither is guessed from a naming
/// convention, and when the two coincide the ref is scanned once.
pub(super) fn derive_refs<Q: CiQueries + ?Sized>(
    queries: &Q,
    branch_heads: &RemoteBranchHeads,
    input: &Value,
    default_branch: Option<&str>,
    bounds: &Bounds,
    notes: &mut Vec<String>,
    retryable_errors: &mut Vec<CiEvidenceError>,
) -> Result<Vec<ScannedRef>, OrbitError> {
    let integration = optional_input_string(input, "integration_branch")
        .or_else(|| optional_input_string(input, "base_branch"))
        .or_else(|| default_branch.map(ToOwned::to_owned));
    let mut refs: Vec<ScannedRef> = Vec::new();

    for (kind, branch) in [
        (RefKind::Integration, integration),
        (RefKind::Release, default_branch.map(ToOwned::to_owned)),
    ] {
        let Some(branch) = branch else {
            notes.push(format!(
                "no {} branch could be derived; that head was not scanned",
                kind.as_str()
            ));
            continue;
        };
        if refs.iter().any(|scanned| scanned.branch == branch) {
            continue;
        }
        let head_sha = match branch_heads.head(&branch) {
            Ok(Some(head)) => Some(head),
            Ok(None) => {
                notes.push(format!(
                    "{} branch '{branch}' has no head on origin; failures there cannot be \
                     compared against a current head",
                    kind.as_str()
                ));
                None
            }
            Err(error) => {
                push_retryable_error(
                    retryable_errors,
                    CiErrorStage::Discovery,
                    CiErrorOperation::RemoteBranchHead,
                    None,
                    &format!("branch {branch}: {error}"),
                );
                None
            }
        };
        refs.push(ScannedRef {
            kind,
            branch,
            head_sha,
            pr_number: None,
            pr_url: None,
        });
    }

    match queries.open_pull_requests(bounds.max_pull_requests) {
        Ok(pull_requests) => {
            if pull_requests.len() as u64 == bounds.max_pull_requests {
                notes.push(format!(
                    "open pull requests were listed at the cap ({}); further open \
                     pull-request heads may exist and were not scanned",
                    bounds.max_pull_requests
                ));
            }
            for pull_request in pull_requests {
                let Some(branch) = pull_request
                    .get("head_branch")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                else {
                    continue;
                };
                // A head already scanned as the integration or release branch
                // would otherwise be listed twice, reporting each of its
                // failures twice.
                if refs.iter().any(|scanned| scanned.branch == branch) {
                    continue;
                }
                refs.push(ScannedRef {
                    kind: RefKind::PullRequest,
                    branch: branch.to_string(),
                    head_sha: pull_request
                        .get("reported_head_sha")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                    pr_number: pull_request.get("number").cloned(),
                    pr_url: pull_request.get("url").cloned(),
                });
            }
        }
        Err(error) => {
            push_retryable_error(
                retryable_errors,
                CiErrorStage::Discovery,
                CiErrorOperation::PrList,
                None,
                &error.to_string(),
            );
            notes.push(
                "open pull requests could not be listed; no pull-request head was scanned"
                    .to_string(),
            );
        }
    }

    Ok(refs)
}

/// Branches that carry a red run but no longer exist on origin or whose pull
/// request was closed, or whose current relevance could not be verified within
/// probe bounds.
///
/// A task branch is deleted when its pull request merges, so its old red runs
/// describe code that either landed — where the landing branch's own runs are
/// the current evidence — or was abandoned. Either way there is no ref left to
/// fix, and treating those runs as current is what let a backlog of merged
/// historical pull requests consume every sweep's investigation budget.
///
/// The probe is authoritative (origin, not a naming convention) and bounded:
/// one repository-wide head query supplies local answers for every branch that
/// actually carries a red run, and none of those answers are requested for a
/// branch already scanned as a landing head or an open pull request. A probe
/// that fails or is skipped due to probe budget keeps its branch deferred rather
/// than assuming it is merged or current.
///
/// A branch that survives on origin is closed when a bounded closed-PR listing
/// holds a pull request for it whose head is still the branch's head. When the
/// global listing reaches its cap, unmatched selected candidates get a
/// branch-specific lookup. A branch with a matching closed pull request is
/// checked for an open pull request on that branch before being retired, so a
/// newer open pull request is not hidden by an older closed one. A closed pull
/// request at an older head does not count: the branch has moved on, and a
/// newer pull request may carry it. Failed lookups leave the candidate
/// deferred with a note.
pub(super) fn probe_branches<Q: CiQueries + ?Sized>(
    queries: &Q,
    branch_heads: &RemoteBranchHeads,
    refs: &[ScannedRef],
    runs: &[Value],
    bounds: &Bounds,
    notes: &mut Vec<String>,
) -> CandidateProbeResults {
    let mut candidates: Vec<&str> = Vec::new();
    for run in runs {
        let branch = run_branch(run);
        if is_dependabot_update(run)
            || branch.is_empty()
            || !run_is_completed(run)
            || !run_is_unsuccessful(run)
        {
            continue;
        }
        if refs.iter().any(|scanned| scanned.branch == branch) || candidates.contains(&branch) {
            continue;
        }
        candidates.push(branch);
    }

    let selected = probe_slots(
        candidates.len(),
        bounds.max_retired_ref_probes,
        bounds.investigation_cursor,
    );

    if candidates.len() > selected.len() {
        notes.push(format!(
            "{} branch(es) carrying red runs were not probed against origin \
             (max_retired_ref_probes={}); their failures remain deferred until verified",
            candidates.len() - selected.len(),
            bounds.max_retired_ref_probes
        ));
    }

    let (closed_pull_requests, lookup_unmatched_branches) = if selected.is_empty() {
        (Vec::new(), false)
    } else {
        match queries.closed_pull_requests(MAX_CLOSED_PULL_REQUESTS) {
            Ok(pull_requests) => {
                let at_cap = pull_requests.len() as u64 == MAX_CLOSED_PULL_REQUESTS;
                if at_cap {
                    notes.push(format!(
                        "closed pull requests were listed at the cap ({MAX_CLOSED_PULL_REQUESTS}); \
                         unmatched candidate branches will be queried by head"
                    ));
                }
                (pull_requests, at_cap)
            }
            Err(error) => {
                let error = redact_all(&error.to_string());
                notes.push(format!(
                    "closed pull requests could not be listed ({error}); candidate branches will \
                     be queried by head before they are classified"
                ));
                (Vec::new(), true)
            }
        }
    };

    let mut retired = std::collections::BTreeSet::new();
    let mut closed = std::collections::BTreeMap::new();
    let mut unverified = std::collections::BTreeMap::new();

    for (index, branch) in candidates.iter().enumerate() {
        if !selected.contains(&index) {
            unverified.insert(
                (*branch).to_string(),
                (
                    CiErrorOperation::RetiredRefBudget,
                    format!(
                        "candidate branch '{branch}' was not probed against origin because \
                         max_retired_ref_probes ({}) was exhausted; its failure remains deferred \
                         until verified",
                        bounds.max_retired_ref_probes
                    ),
                ),
            );
            continue;
        }

        match branch_heads.head(branch) {
            Ok(None) => {
                retired.insert((*branch).to_string());
            }
            Ok(Some(head)) => {
                let pull_request = closed_pull_request_at_head(&closed_pull_requests, branch, &head)
                    .cloned()
                    .or_else(|| {
                        if !lookup_unmatched_branches {
                            return None;
                        }
                        match queries.closed_pull_requests_for_branch(branch) {
                            Ok(pull_requests) => {
                                let match_at_head =
                                    closed_pull_request_at_head(&pull_requests, branch, &head)
                                    .cloned();
                                if match_at_head.is_none()
                                    && pull_requests.len() as u64 == MAX_CLOSED_PULL_REQUESTS
                                {
                                    let message = format!(
                                        "closed pull requests for candidate branch '{branch}' were \
                                         listed at the cap ({MAX_CLOSED_PULL_REQUESTS}) without \
                                         matching the current origin head; its failure remains deferred"
                                    );
                                    notes.push(message.clone());
                                    unverified.insert(
                                        (*branch).to_string(),
                                        (
                                            CiErrorOperation::ClosedPullRequestHeadPageTruncated,
                                            message,
                                        ),
                                    );
                                }
                                match_at_head
                            }
                            Err(error) => {
                                let error = redact_all(&error.to_string());
                                let message = format!(
                                    "closed pull requests for candidate branch '{branch}' could not \
                                     be listed ({error}); its failure remains deferred until verified"
                                );
                                notes.push(message.clone());
                                unverified.insert(
                                    (*branch).to_string(),
                                    (CiErrorOperation::ClosedPullRequestHead, message),
                                );
                                None
                            }
                        }
                    });
                if let Some(pull_request) = pull_request {
                    match queries.open_pull_requests_for_branch(branch) {
                        Ok(open_pull_requests)
                            if open_pull_requests.iter().any(|open_pull_request| {
                                open_pull_request.get("head_branch").and_then(Value::as_str)
                                    == Some(*branch)
                            }) =>
                        {
                            notes.push(format!(
                                "branch '{branch}' has an open pull request despite an older \
                                 closed pull request at the same head; its failure remains current"
                            ));
                        }
                        Ok(open_pull_requests)
                            if open_pull_requests.len() as u64 == MAX_CLOSED_PULL_REQUESTS =>
                        {
                            let message = format!(
                                "open pull requests for candidate branch '{branch}' were listed at \
                                 the cap ({MAX_CLOSED_PULL_REQUESTS}); its failure remains deferred"
                            );
                            notes.push(message.clone());
                            unverified.insert(
                                (*branch).to_string(),
                                (CiErrorOperation::OpenPullRequestHeadPageTruncated, message),
                            );
                        }
                        Ok(_) => {
                            closed.insert((*branch).to_string(), pull_request);
                        }
                        Err(error) => {
                            let error = redact_all(&error.to_string());
                            let message = format!(
                                "open pull requests for candidate branch '{branch}' could not be \
                                 listed ({error}); its failure remains deferred"
                            );
                            notes.push(message.clone());
                            unverified.insert(
                                (*branch).to_string(),
                                (CiErrorOperation::OpenPullRequestHead, message),
                            );
                        }
                    }
                }
            }
            Err(error) => {
                let error = redact_all(&error.to_string());
                notes.push(format!(
                    "branch '{branch}' could not be checked against origin ({error}); its \
                     failure remains deferred until verified"
                ));
                unverified.insert(
                    (*branch).to_string(),
                    (
                        CiErrorOperation::RemoteBranchHead,
                        format!(
                            "candidate branch '{branch}' could not be checked against origin \
                             ({error}); its failure remains deferred until verified"
                        ),
                    ),
                );
            }
        }
    }

    CandidateProbeResults {
        retired,
        closed,
        unverified,
    }
}

fn closed_pull_request_at_head<'a>(
    pull_requests: &'a [Value],
    branch: &str,
    head: &str,
) -> Option<&'a Value> {
    pull_requests.iter().find(|pull_request| {
        pull_request.get("head_branch").and_then(Value::as_str) == Some(branch)
            && pull_request
                .get("reported_head_sha")
                .and_then(Value::as_str)
                == Some(head)
    })
}

/// Which candidate branches this sweep probes against origin.
///
/// If candidate count exceeds the probe budget, the prefix of slots probes the
/// newest candidates while the final slot rotates through overflow candidates
/// with each advancing cursor so all candidates eventually get probed without
/// starvation.
fn probe_slots(candidates: usize, budget: usize, cursor: u64) -> std::collections::BTreeSet<usize> {
    let attempted = candidates.min(budget);
    let mut slots: std::collections::BTreeSet<usize> = (0..attempted).collect();
    if candidates <= attempted || attempted == 0 {
        return slots;
    }
    let rotating = attempted - 1;
    slots.remove(&rotating);
    let overflow = candidates - rotating;
    slots.insert(rotating + (cursor % overflow as u64) as usize);
    slots
}

pub(super) fn evidence_head(scanned: &ScannedRef) -> CiEvidenceHead {
    CiEvidenceHead {
        kind: Some(scanned.kind.as_str().into()),
        branch: Some(scanned.branch.clone()),
        current_head_sha: scanned.head_sha.clone().into(),
        pr_number: scanned.pr_number.as_ref().and_then(Value::as_u64).into(),
        pr_url: scanned
            .pr_url
            .as_ref()
            .and_then(Value::as_str)
            .map(str::to_owned)
            .into(),
        ..Default::default()
    }
}
