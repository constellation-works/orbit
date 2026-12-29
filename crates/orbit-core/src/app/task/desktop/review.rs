use orbit_common::OrbitError;
use orbit_types::desktop::{DesktopReviewDecision, DesktopReviewVerdict};
use orbit_types::task::{GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskStatus};
use orbit_types::workflow::handoff::AcceptedHandoff;

use super::execution::{HandoffPullRequest, pull_number};
use super::execution::{
    desktop_foreign_execution, observe_handoff_pull_request, read_pull_request_status,
};
use super::validation::{bounded_text, criteria, invalid};
use crate::app::port::TaskJob;
use crate::app::port::TaskReview;
use crate::app::task;
use crate::app::task::{TaskPublicationPort, TaskReviewPort};
use crate::runtime::Run;
use crate::runtime::Stored;

/// The evidence forms a verdict accepts, spelled as a captain writes them. Both
/// evidence refusals repeat this list, so a refused entry can be corrected from
/// the message alone.
const ACCEPTED_EVIDENCE: &str = concat!(
    "Accepted evidence: `execution_summary` when the execution summary is non-empty; ",
    "an artifact path exactly as `orbit task show` lists it, with no `artifact:` prefix; ",
    "an external reference URL; the linked pull request URL; or the task's current run ID.",
);

/// The pull request a desktop review binds to, read from the provider by its
/// exact identity.
pub(super) struct DesktopPullRequest {
    /// The head the provider reports now.
    pub(super) head: String,
    pub(super) url: Option<String>,
    /// Why this head cannot complete the task, when it cannot. Reviewing it
    /// is still allowed.
    pub(super) completion_refusal: Option<String>,
}

/// Where the pull request's identity comes from.
enum PullRequestSource {
    /// The task's own PR reference: a URL, or a bare number.
    Reference {
        selector: String,
        url: Option<String>,
    },
    /// The exact native publication, already authenticated against its provider.
    Native(DesktopPullRequest),
    /// The handoff this owner accepted from the linked foreign run.
    Handoff {
        number: u64,
        accepted: Box<AcceptedHandoff>,
    },
}

pub(super) fn desktop_validate_verdict(
    rt: &Stored,
    task: &Task,
    verdict: &DesktopReviewVerdict,
    pull_request: Option<&DesktopPullRequest>,
) -> Result<(), OrbitError> {
    if task.status != TaskStatus::Review {
        return Err(invalid("review decisions require review state"));
    }
    bounded_text(&verdict.rationale, true)?;
    if task.job_run_id != verdict.expected_run_id {
        let message = match task.job_run_id.as_deref() {
            Some(run) => format!(
                "reviewed run binding changed: expected_run_id must be the current run {run}"
            ),
            None => concat!(
                "reviewed run binding changed: the task has no current run, ",
                "so expected_run_id must be null",
            )
            .to_string(),
        };
        return Err(invalid(&message));
    }
    criteria(&task.acceptance_criteria)?;
    if verdict.criteria.len() != task.acceptance_criteria.len()
        || verdict.evidence.is_empty()
        || verdict.evidence.len() > 100
    {
        return Err(invalid(
            "review verdict must cover every criterion and cite current evidence",
        ));
    }
    let manifest = task::get_task_artifact_manifest(rt, &task.id)?;
    let known = |e: &str| {
        e == "execution_summary" && !task.execution_summary.trim().is_empty()
            || manifest.iter().any(|a| a.path == e)
            || task
                .external_refs
                .iter()
                .any(|r| r.url.as_deref() == Some(e))
            || pull_request.is_some_and(|pr| pr.url.as_deref() == Some(e))
            || task.job_run_id.as_deref() == Some(e)
    };
    for e in &verdict.evidence {
        if !known(e) {
            return Err(invalid(&format!(
                "review evidence must reference current summary, run, artifact or external reference: rejected {}. {ACCEPTED_EVIDENCE}",
                quoted(e)
            )));
        }
    }
    for (index, (expected, actual)) in task
        .acceptance_criteria
        .iter()
        .zip(&verdict.criteria)
        .enumerate()
    {
        let criterion = format!("acceptance criterion {} {}", index + 1, quoted(expected));
        if &actual.criterion != expected {
            return Err(invalid(&format!(
                "the verdict's outcome for {criterion} names different criterion text"
            )));
        }
        if actual.evidence.is_empty() || actual.evidence.len() > 100 {
            return Err(invalid(&format!(
                "{criterion} must cite between 1 and 100 evidence entries"
            )));
        }
        if let Some(entry) = actual.evidence.iter().find(|e| !known(e)) {
            return Err(invalid(&format!(
                "{criterion} cites unavailable evidence {}. {ACCEPTED_EVIDENCE}",
                quoted(entry)
            )));
        }
        if verdict.decision == DesktopReviewDecision::Accept && !actual.met {
            return Err(invalid(&format!(
                "{criterion} is unmet, and an accepted verdict needs every criterion met"
            )));
        }
    }
    Ok(())
}

/// A refused value as a refusal quotes it. Cut short, so one long entry cannot
/// flood the message.
fn quoted(value: &str) -> String {
    const LIMIT: usize = 120;
    let mut shown: String = value.chars().take(LIMIT).collect();
    if value.chars().count() > LIMIT {
        shown.push('…');
    }
    format!("{shown:?}")
}

pub(super) fn desktop_observe_pr_head(
    rt: &Run,
    task: &Task,
    verdict: &DesktopReviewVerdict,
    complete: bool,
) -> Result<Option<DesktopPullRequest>, OrbitError> {
    let mut pull_request = desktop_current_pull_request(rt, task)?;
    if pull_request.is_none() && verdict.expected_head.is_some() && !complete {
        pull_request = manually_linked_pull_request(rt, task)?;
    }
    if verdict.expected_head.as_deref() != pull_request.as_ref().map(|pr| pr.head.as_str()) {
        return Err(invalid("linked PR head changed since review"));
    }
    Ok(pull_request)
}

/// The pull request a manual link names, while it is still at the linked
/// head. A verdict that names a head may review it; it never completes the
/// task, which stays the link's own settlement.
fn manually_linked_pull_request(
    rt: &Run,
    task: &Task,
) -> Result<Option<DesktopPullRequest>, OrbitError> {
    let history = task::get_task_history(rt.stored(), &task.id)?;
    let Some(link) = task::linked_delivery_head(&history) else {
        return Ok(None);
    };
    let status = read_pull_request_status(rt, &link.url)?;
    if status.number != Some(link.pull_request)
        || !status
            .url
            .as_deref()
            .is_some_and(|url| same_pull_request_url(url, &link.url))
    {
        return Err(invalid(
            "the provider answered for a different pull request than the task links",
        ));
    }
    if status.head_sha.as_deref() != Some(link.head.as_str()) {
        return Err(invalid(
            "the linked pull request moved past the linked head; link its current head first",
        ));
    }
    Ok(Some(DesktopPullRequest {
        head: link.head,
        url: status.url,
        completion_refusal: None,
    }))
}

/// The task's pull request as the provider reports it now, looked up by
/// its exact identity rather than found in a bounded recent-PR listing.
pub(super) fn desktop_current_pull_request(
    rt: &Run,
    task: &Task,
) -> Result<Option<DesktopPullRequest>, OrbitError> {
    let Some(source) = desktop_pull_request_source(rt, task)? else {
        return Ok(None);
    };
    match source {
        PullRequestSource::Native(pull_request) => Ok(Some(pull_request)),
        PullRequestSource::Reference { selector, url } => {
            let status = read_pull_request_status(rt, &selector)?;
            let head = status
                .head_sha
                .clone()
                .ok_or_else(|| invalid(&format!("the provider reported no head for {selector}")))?;
            if url.is_some() && status.url != url {
                return Err(invalid(
                    "the provider answered for a different pull request than the task links",
                ));
            }
            let completion_refusal = moved_publication_refusal(rt, task, &head, &status);
            Ok(Some(DesktopPullRequest {
                head,
                url: status.url,
                completion_refusal,
            }))
        }
        PullRequestSource::Handoff { number, accepted } => {
            let pull_request = observe_handoff_pull_request(rt, number, &accepted)?;
            let completion_refusal =
                handoff_completion_refusal(rt, task, &accepted, &pull_request)?;
            Ok(Some(DesktopPullRequest {
                head: pull_request.head,
                url: Some(pull_request.url),
                completion_refusal,
            }))
        }
    }
}

/// Select from authenticated execution evidence when references include
/// history. An accepted foreign handoff needs no task PR reference.
fn desktop_pull_request_source(
    rt: &Run,
    task: &Task,
) -> Result<Option<PullRequestSource>, OrbitError> {
    let refs: Vec<_> = task
        .external_refs
        .iter()
        .filter(|r| r.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
        .collect();
    let foreign = desktop_foreign_execution(rt.stored(), task)?;
    if let Some((number, accepted)) = foreign
        .as_ref()
        .and_then(|foreign| foreign.pull_request_handoff())
    {
        let url = format!(
            "https://github.com/{}/pull/{number}",
            accepted.handoff.candidate.repository
        );
        validate_publication_references(task, number, &url, true)?;
        return Ok(Some(PullRequestSource::Handoff {
            number,
            accepted: Box::new(accepted.clone()),
        }));
    }
    if foreign.is_none() && refs.len() > 1 {
        let proof = TaskJob(rt).native_publication_identity(task)?;
        let number = proof
            .number
            .parse::<u64>()
            .map_err(|_| invalid("native publication has no exact pull request number"))?;
        if number == 0 || proof.number != number.to_string() {
            return Err(invalid(
                "native publication has an inexact pull request number",
            ));
        }
        let remote = git2::Repository::open(&rt.base().paths().repo_root)
            .and_then(|repository| repository.config()?.get_string("remote.origin.url"))
            .map_err(|_| invalid("native publication repository identity is unavailable"))?;
        let repository = orbit_types::workspace::git_remote_identity(&remote)
            .map_err(|_| invalid("native publication repository identity is invalid"))?;
        let repository = repository.strip_prefix("github.com/").ok_or_else(|| {
            invalid("native publication requires an exact GitHub repository identity")
        })?;
        // The identity is lowercased for comparison; the forge's URLs keep
        // the repository's canonical case.
        let url = format!("https://github.com/{repository}/pull/{number}");
        if !proof
            .url
            .as_deref()
            .is_some_and(|proof_url| same_pull_request_url(proof_url, &url))
        {
            return Err(invalid("native publication URL and repository disagree"));
        }
        validate_publication_references(task, number, &url, false)?;
        let status = read_pull_request_status(rt, &number.to_string())?;
        if status.number != Some(number)
            || !status
                .url
                .as_deref()
                .is_some_and(|status_url| same_pull_request_url(status_url, &url))
            || status.head_branch.as_deref() != Some(proof.branch.as_str())
            || status.base_branch.as_deref() != Some(proof.base_branch.as_str())
            || status.head_sha.as_deref() != Some(proof.head.as_str())
        {
            return Err(invalid(
                "the provider no longer matches the authenticated native publication",
            ));
        }
        // The provider's own URL names the reviewed pull request, so
        // evidence citing it matches the forge's canonical form.
        return Ok(Some(PullRequestSource::Native(DesktopPullRequest {
            head: proof.head,
            url: status.url,
            completion_refusal: None,
        })));
    }
    if refs.len() > 1 {
        return Err(invalid(
            "desktop completion requires authenticated current publication evidence for multiple PR references",
        ));
    }
    Ok(refs.first().map(|reference| PullRequestSource::Reference {
        selector: reference
            .url
            .clone()
            .unwrap_or_else(|| reference.id.clone()),
        url: reference.url.clone(),
    }))
}

/// Why a task whose stopped native run published a different head than
/// the pull request's current `head` cannot complete, or `None`. Such a
/// head completes only once it merged as a verified base refresh of the
/// published head, the check settlement applies; any other commit on it
/// inherits none of the run's evidence. A task with no authenticated
/// stopped publication keeps the plain reference rule.
fn moved_publication_refusal(
    rt: &Run,
    task: &Task,
    head: &str,
    status: &orbit_engine::PullRequestStatus,
) -> Option<String> {
    let proof = TaskJob(rt)
        .stopped_publication_identity(task)
        .ok()
        .flatten()?;
    if proof.head == head {
        return None;
    }
    let moved = format!(
        "pull request head {head} is not the head {} the delivery published",
        proof.head
    );
    let merge_commit = status.merge_commit.as_deref().filter(|_| {
        status
            .state
            .as_deref()
            .is_some_and(|state| state.eq_ignore_ascii_case("merged"))
    });
    let (Some(merge_commit), Some(source_branch), Some(landing_branch), Ok(number)) = (
        merge_commit,
        status.head_branch.as_deref(),
        status.base_branch.as_deref(),
        proof.number.parse::<u64>(),
    ) else {
        return Some(format!(
            "{moved}; it completes once it merges as the published head plus base merges"
        ));
    };
    if source_branch != proof.branch || landing_branch != proof.base_branch {
        return Some(format!(
            "{moved}, and its branches differ from the publication's"
        ));
    }
    orbit_engine::verify_merged_base_refresh(
        rt.base().env(),
        &rt.base().paths().repo_root,
        &orbit_engine::MergedBaseRefresh {
            published_head: &proof.head,
            merged_head: head,
            source_branch,
            landing_branch,
            pull_request: number,
            merge_commit,
        },
    )
    .err()
    .map(|error| {
        format!(
            "{error}; for a stopped local delivery, an operator must verify the merged head, \
             review and validation evidence and use the explicit task completion transition"
        )
    })
}

/// A handed-off delivery completes only once its own pull request merged
/// into the landing branch, and only with evidence for the head that
/// merged. The handoff's validation and review bind to its candidate; a
/// head changed after handoff (a base merge, a manual fix) inherits
/// neither, and completes only on an accepted review reconciliation of
/// exactly that head.
fn handoff_completion_refusal(
    rt: &Run,
    task: &Task,
    accepted: &AcceptedHandoff,
    pull_request: &HandoffPullRequest,
) -> Result<Option<String>, OrbitError> {
    if !pull_request.merged() {
        return Ok(Some(format!(
            "pull request #{} has not merged (state {}); a handed-off delivery completes \
             once its pull request merges",
            pull_request.number, pull_request.state
        )));
    }
    if pull_request.head == accepted.handoff.candidate.candidate.commit {
        return Ok(None);
    }
    TaskReview(rt).merged_head_reconciliation_refusal(task, accepted, pull_request)
}

/// References corroborate authenticated delivery identity; their order has no
/// authority. Keep historical references while refusing contradictory aliases.
fn validate_publication_references(
    task: &Task,
    number: u64,
    url: &str,
    allow_absent: bool,
) -> Result<(), OrbitError> {
    let mut associated = false;
    for reference in task
        .external_refs
        .iter()
        .filter(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
    {
        if reference.id == number.to_string() {
            if reference
                .url
                .as_deref()
                .is_some_and(|reference_url| !same_pull_request_url(reference_url, url))
            {
                return Err(invalid(
                    "the task's PR reference contradicts its authenticated publication URL",
                ));
            }
            associated = true;
        } else if reference
            .url
            .as_deref()
            .is_some_and(|reference_url| pull_number(reference_url) == Some(number))
        {
            return Err(invalid(
                "the task's PR reference contradicts its authenticated publication number",
            ));
        }
    }
    if !associated && !allow_absent {
        return Err(invalid(
            "the task's PR references do not identify its authenticated publication",
        ));
    }
    Ok(())
}

/// Two pull-request URLs name the same pull request when they differ only in
/// ASCII case: GitHub owner and repository names are case-insensitive, and the
/// forge reports them in canonical case.
fn same_pull_request_url(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}
