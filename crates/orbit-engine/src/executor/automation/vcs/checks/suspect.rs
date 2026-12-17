//! A stale base result cannot attribute an untouched-file failure to a PR.

use orbit_common::OrbitError;
use orbit_types::workflow::{
    CI_BASE_SUSPECT_EVENT, CI_CHECK_RERUN_EVENT, CiBaseSuspectLegacy, CiBaseSuspectRecord,
    CiCheckRerunRecord,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

use super::changed_path::candidate_changed_paths;
use super::history::{HistoryWrite, record_check_history};
use super::jobs;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, VcsEnvironment};
use crate::executor::automation::ci::log_signature;
use crate::executor::automation::vcs::git::{git_output, git_output_paths};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::operations::{
    CiCommitJobEvidence, CiCommitJobsAnswer, CiJobConclusion, CiJobEvent, CiJobObservation,
    CiJobStatus,
};

/// Whether an untouched-path failure needs same-check base and PR-rerun evidence.
pub(super) enum UntouchedBaseEvidence {
    Unrelated,
    Waiting(String),
    PassingBaseRun,
}

/// One failed job with its read log and normalized signature.
pub(super) struct LoggedFailure<'a> {
    pub(super) job: &'a CiCommitJobEvidence,
    pub(super) log: &'a str,
    pub(super) signature: &'a str,
}

/// The commits a base re-check compares: the pull request head, the base it
/// forked from, the base branch and its tip.
pub(super) struct BaseRecheck<'a, H: ?Sized> {
    pub(super) host: &'a H,
    pub(super) workspace: &'a Path,
    pub(super) head: &'a str,
    pub(super) base: &'a str,
    pub(super) tip: &'a str,
    pub(super) base_branch: &'a str,
}

/// The earlier failed attempt a rerun receipt or base-suspect note records.
struct PriorFailure {
    head: Option<String>,
    run: Option<u64>,
    completed: Option<chrono::DateTime<chrono::FixedOffset>>,
    attempt: Option<u64>,
}

/// [ORB-25926] A same-check base-branch pass that proves a base-suspect
/// failure's base innocent.
pub(super) struct GreenBaseProof {
    /// The push run whose same check passed.
    pub(super) run_id: Option<u64>,
    /// The base-branch commit that run tested; it contains the candidate's base.
    pub(super) base_sha: String,
    /// The base-branch tip read for a same-check failure.
    pub(super) tip: String,
}

/// A mixed failure's candidate attribution needs its own changed source.
pub(super) fn cites_changed_candidate(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    head: &str,
    base: &str,
    log: &str,
) -> Result<bool, OrbitError> {
    let cited =
        repository_citations(process_env, workspace, head, log).map_err(OrbitError::Execution)?;
    let changed = candidate_changed_paths(process_env, workspace, base, head)?;
    Ok(cited.iter().any(|path| changed.contains(path)))
}

/// Build a suspect record without losing unavailable or malformed job fields.
pub(super) fn base_suspect_record(
    base: &str,
    head: &str,
    check: &str,
    signature: &str,
    job: &CiCommitJobEvidence,
    pr_number: Option<u64>,
    reason: &str,
) -> CiBaseSuspectRecord {
    CiBaseSuspectRecord {
        base: Some(base.to_string()),
        head: Some(head.to_string()),
        check: Some(check.to_string()),
        signature: Some(signature.to_string()),
        run_id: base_suspect_legacy_number(&job.run_id),
        job_id: base_suspect_legacy_number(&job.job_id),
        run_attempt: base_suspect_legacy_number(&job.run_attempt),
        pr_number,
        event: base_suspect_legacy_event(&job.event),
        started_at: base_suspect_legacy_text(&job.started_at),
        completed_at: base_suspect_legacy_text(&job.completed_at),
        reason: Some(reason.to_string()),
        legacy_pull_requests: Vec::new(),
    }
}

/// Lossless projection of a numeric job observation into a base-suspect
/// legacy field: missing, null and malformed observations keep their shape.
fn base_suspect_legacy_number(observation: &CiJobObservation<u64>) -> CiBaseSuspectLegacy<u64> {
    match observation {
        CiJobObservation::Missing => CiBaseSuspectLegacy::Missing,
        CiJobObservation::Null => CiBaseSuspectLegacy::Null,
        CiJobObservation::Known { value, .. } => CiBaseSuspectLegacy::Known(*value),
        CiJobObservation::Malformed(wire) => CiBaseSuspectLegacy::Unreadable(wire.clone()),
    }
}

/// Lossless projection of a text job observation; see
/// [`base_suspect_legacy_number`].
fn base_suspect_legacy_text(observation: &CiJobObservation<String>) -> CiBaseSuspectLegacy<String> {
    match observation {
        CiJobObservation::Missing => CiBaseSuspectLegacy::Missing,
        CiJobObservation::Null => CiBaseSuspectLegacy::Null,
        CiJobObservation::Known { value, .. } => CiBaseSuspectLegacy::Known(value.clone()),
        CiJobObservation::Malformed(wire) => CiBaseSuspectLegacy::Unreadable(wire.clone()),
    }
}

/// Lossless projection of a job-event observation; the recorded token is
/// the provider's original text.
fn base_suspect_legacy_event(
    observation: &CiJobObservation<CiJobEvent>,
) -> CiBaseSuspectLegacy<String> {
    match observation {
        CiJobObservation::Missing => CiBaseSuspectLegacy::Missing,
        CiJobObservation::Null => CiBaseSuspectLegacy::Null,
        CiJobObservation::Known { wire, .. } => match wire.as_str() {
            Some(token) => CiBaseSuspectLegacy::Known(token.to_string()),
            None => CiBaseSuspectLegacy::Unreadable(wire.clone()),
        },
        CiJobObservation::Malformed(wire) => CiBaseSuspectLegacy::Unreadable(wire.clone()),
    }
}

/// Independently guard the repair evidence path, including job-level recovery.
pub(super) fn watcher_suspicion<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    tasks: &[String],
    head: &str,
    base_branch: Option<&str>,
    failure: LoggedFailure<'_>,
    pr_number: Option<u64>,
) -> Result<Option<String>, String> {
    let LoggedFailure {
        job,
        log,
        signature,
    } = failure;
    let paths = repository_citations(
        &host.run_settings().execution.delivery,
        workspace,
        head,
        log,
    )?;
    if paths.is_empty() {
        return Ok(None);
    }
    let branch = base_branch.ok_or("the failed check's base branch could not be established")?;
    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    let tip = git_output(
        &host.run_settings().execution.delivery,
        workspace,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/remotes/origin/{branch}^{{commit}}"),
        ],
    )
    .or_else(|_| {
        git_output(
            &host.run_settings().execution.delivery,
            workspace,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{branch}^{{commit}}"),
            ],
        )
    })
    .map_err(|error| format!("the failed check's base could not be read: {error}"))?;
    let base = git_output(
        &host.run_settings().execution.delivery,
        workspace,
        &["merge-base", head, tip.trim()],
    )
    .map_err(|error| error.to_string())?;
    let evidence = untouched_base_evidence(
        BaseRecheck {
            host,
            workspace,
            head,
            base: base.trim(),
            tip: tip.trim(),
            base_branch: branch,
        },
        job,
        paths,
    )?;
    match evidence {
        UntouchedBaseEvidence::Waiting(reason) => Ok(Some(reason)),
        UntouchedBaseEvidence::PassingBaseRun
            if !has_matching_candidate_rerun(
                host,
                tasks,
                head,
                job,
                &jobs::job_label(job),
                signature,
                pr_number,
            ) =>
        {
            let reason = format!(
                "base-suspect: '{}' has a successful same-check base run, but head {head} \
                 has no unchanged-head pull_request rerun with the same failure signature; \
                 a base pass alone does not authorize repair",
                jobs::job_label(job),
            );
            // Retain this first failure so a later unchanged-head rerun with
            // the same signature can be matched by
            // `has_matching_candidate_rerun`, even when no landing or
            // auto-fix pass runs to record it (for example, completion's
            // final recovery with auto-fix disabled).
            let record = base_suspect_record(
                tip.trim(),
                head,
                &jobs::job_label(job),
                signature,
                job,
                pr_number,
                &reason,
            );
            // A refused write must keep the hold: an error here would reach
            // completion's final recovery as an unjudged failure. The next
            // observation of this failure records it again.
            if let Err(error) = record_base_suspect(host, tasks, &record, None) {
                tracing::warn!(%error, "base-suspect: the first failure could not be recorded; holding it and recording it on a later observation");
            }
            Ok(Some(reason))
        }
        UntouchedBaseEvidence::Unrelated | UntouchedBaseEvidence::PassingBaseRun => Ok(None),
    }
}

/// The repository files a log cites at `head`. A relative citation must
/// name a blob there. An absolute one, such as a runner's checkout path,
/// names the longest of its trailing component paths that is a blob there;
/// a citation outside the checkout that happens to match one only delays a
/// repair until the base's fresh run decides.
fn repository_citations(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    head: &str,
    log: &str,
) -> Result<BTreeSet<String>, String> {
    let cited = log_signature::cited_location_paths(log);
    if cited.is_empty() {
        return Ok(BTreeSet::new());
    }
    let blobs = git_output_paths(
        process_env,
        workspace,
        &["ls-tree", "-r", "-z", "--name-only", "--full-tree", head],
    )
    .map_err(|error| format!("the files of head {head} could not be listed: {error}"))?
    .into_iter()
    .collect::<BTreeSet<_>>();
    let in_repository = |path: &str| blobs.contains(path);
    Ok(cited
        .iter()
        .filter_map(|path| match path.strip_prefix('/') {
            None => in_repository(path).then_some(path.as_str()),
            Some(absolute) => absolute
                .match_indices('/')
                .map(|(at, _)| &absolute[at + 1..])
                .find(|suffix| in_repository(suffix)),
        })
        .map(str::to_string)
        .collect())
}

/// Whether a matching base check passes. A pass alone only authorizes one
/// unchanged-head pull-request rerun; only a repeated signature on that
/// rerun can attribute the failure to the candidate.
pub(super) fn stale_untouched_failure<H: HostEnvironment + ?Sized>(
    recheck: BaseRecheck<'_, H>,
    job: &CiCommitJobEvidence,
    log: &str,
) -> Result<UntouchedBaseEvidence, String> {
    let paths = repository_citations(
        &recheck.host.run_settings().execution.delivery,
        recheck.workspace,
        recheck.head,
        log,
    )?;
    untouched_base_evidence(recheck, job, paths)
}

/// Whether `log` cites only repository files the candidate did not change
/// from `base` to `head`: the precondition for a base-suspect failure.
pub(super) fn is_untouched_failure(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    head: &str,
    base: &str,
    log: &str,
) -> Result<bool, String> {
    let paths = repository_citations(process_env, workspace, head, log)?;
    if paths.is_empty() {
        return Ok(false);
    }
    let changed = candidate_changed_paths(process_env, workspace, base, head)
        .map_err(|error| error.to_string())?;
    Ok(paths.is_disjoint(&changed))
}

/// Whether `other` started at or after `job` completed. Missing or
/// unparseable timestamps are never fresh evidence.
pub(super) fn started_after_completion(
    job: &CiCommitJobEvidence,
    other: &CiCommitJobEvidence,
) -> bool {
    let completed = job.completed_time;
    let started = other.started_time;
    match (completed, started) {
        (Some(completed), Some(started)) => started >= completed,
        _ => false,
    }
}

fn untouched_base_evidence<H: HostEnvironment + ?Sized>(
    recheck: BaseRecheck<'_, H>,
    job: &CiCommitJobEvidence,
    paths: BTreeSet<String>,
) -> Result<UntouchedBaseEvidence, String> {
    let BaseRecheck {
        host,
        workspace,
        head,
        base,
        tip,
        base_branch,
    } = recheck;
    if paths.is_empty() {
        return Ok(UntouchedBaseEvidence::Unrelated);
    }
    let changed = candidate_changed_paths(
        &host.run_settings().execution.delivery,
        workspace,
        base,
        head,
    )
    .map_err(|error| error.to_string())?;
    if !paths.is_disjoint(&changed) {
        return Ok(UntouchedBaseEvidence::Unrelated);
    }
    let response = host
        .run_private_vcs_operation(
            operations::CI_COMMIT_JOBS,
            json!({"commit":base,"workspace_path":workspace,"latest_push_branch":base_branch,"base_push_tip":tip}),
        )
        .map_err(|error| format!("the base re-check on {tip} could not be read: {error}"))?;
    let base_jobs = CiCommitJobsAnswer::decode_response(response)
        .ok_or("the base re-check carried no job list")?
        .jobs;
    if base_jobs.iter().any(|base_job| {
        jobs::same_job(base_job, job)
            && base_job.run_status.value() == Some(&CiJobStatus::Completed)
            && base_job.status.value() == Some(&CiJobStatus::Completed)
            && base_job.conclusion.value() == Some(&CiJobConclusion::Success)
    }) {
        return Ok(UntouchedBaseEvidence::PassingBaseRun);
    }
    Ok(UntouchedBaseEvidence::Waiting(format!(
        "base-suspect: its cited repository files ({}) are outside the candidate's changed paths; \
         waiting for a successful same-check push run of '{}' from base {base} through {tip} and an \
         unchanged-head pull_request rerun with the same failure signature; a base pass alone does not authorize repair",
        paths.into_iter().take(20).collect::<Vec<_>>().join(", "),
        jobs::job_label(job),
    )))
}

/// Whether `job` is authenticated provider evidence of a `pull_request`
/// run for `pr_number` on `head`: the event, the PR association and the
/// tested head must all agree. Metadata that names no PR, or a different
/// one, is not a PR rerun.
pub(super) fn is_verified_pull_request_job(
    job: &CiCommitJobEvidence,
    pr_number: Option<u64>,
    head: &str,
) -> bool {
    if job.event.value() != Some(&CiJobEvent::PullRequest) {
        return false;
    }
    if let Some(sha) = job.head_sha.text()
        && sha != head
    {
        return false;
    }
    let Some(pr_number) = pr_number else {
        return false;
    };
    job.association.numbers.contains(&pr_number)
}

/// Whether task history records an earlier failed attempt with this same
/// signature on the same head, and the current job is a verified rerun of
/// that same provider run: a `pull_request` execution for the same PR and
/// head, with the same run identity and a later attempt, starting after
/// the earlier attempt completed. A suspicion record alone proves no
/// rerun was requested, and a different run — a later push or
/// workflow_dispatch run on the same head, or a rerun of another run —
/// is not a rerun of the recorded failure. The first failure is retained
/// before the rerun is requested, so a resumed landing or auto-fix can
/// recognize the same evidence as an in-process rerun; a durable
/// `ci_check_rerun` note written before PR identity was recorded still
/// qualifies when the current job itself carries that identity.
pub(super) fn has_matching_candidate_rerun<H: RunLifecycle + ?Sized>(
    host: &H,
    tasks: &[String],
    head: &str,
    job: &CiCommitJobEvidence,
    check: &str,
    signature: &str,
    pr_number: Option<u64>,
) -> bool {
    if !is_verified_pull_request_job(job, pr_number, head) {
        return false;
    }
    let current_start = job.started_time;
    let Some(current_start) = current_start else {
        return false;
    };
    let (Some(current_run), Some(current_attempt)) =
        (job.run_id.number(), job.run_attempt.number())
    else {
        return false;
    };
    for task in tasks {
        let Ok(history) = host.get_task_history(task) else {
            continue;
        };
        let reservations = history
            .iter()
            .filter(|entry| entry.event == orbit_types::workflow::CI_RERUN_RESERVED_EVENT)
            .map(|entry| {
                orbit_types::workflow::CiRerunPlan::from_reservation_entry(entry)
                    .filter(|plan| plan.schema_version == 1)
            })
            .collect::<Option<Vec<_>>>();
        let Some(reservations) = reservations else {
            return false;
        };
        let same_head = reservations
            .iter()
            .filter(|plan| plan.head_sha == head && plan.pr_number.parse::<u64>().ok() == pr_number)
            .collect::<Vec<_>>();
        if same_head.windows(2).any(|pair| pair[0] != pair[1]) {
            return false;
        }
        for plan in same_head {
            if job.repository_id.number() != Some(plan.repository_id)
                || job.repository.text() != Some(plan.repository.as_str())
                || job.head_branch.text() != Some(plan.head_branch.as_str())
                || job.head_sha.text() != Some(head)
            {
                return false;
            }
            if plan.head_sha != head
                || plan.pr_number.parse::<u64>().ok() != pr_number
                || plan.run_id != current_run
                || plan.run_attempt.checked_add(1) != Some(current_attempt)
                || job.workflow_id.number() != Some(plan.workflow_id)
            {
                continue;
            }
            for root in &plan.roots {
                let prior = plan
                    .failed_jobs
                    .iter()
                    .find(|prior| prior["id"].as_u64() == Some(root.job_id));
                if root.classification == "flaky"
                    && root.check == check
                    && root.signature == signature
                    && prior.is_some_and(|prior| {
                        job.name.matches_legacy(&prior["name"])
                            && prior["completed_at"]
                                .as_str()
                                .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
                                .is_some_and(|completed| current_start >= completed)
                    })
                {
                    return true;
                }
            }
        }
        for entry in &history {
            let prior = match entry.event.as_str() {
                CI_CHECK_RERUN_EVENT => {
                    let Some(receipt) =
                        CiCheckRerunRecord::from_history_note(entry.note.as_deref())
                    else {
                        continue;
                    };
                    // A receipt that names a different PR cannot be this PR's rerun.
                    if names_other_pull_request(receipt.pull_request_numbers(), pr_number)
                        || !receipt.reran_pull_request()
                    {
                        continue;
                    }
                    let Some(rerun) = receipt.jobs.iter().find(|rerun| {
                        rerun.check.as_deref() == Some(check)
                            && rerun.signature.as_deref() == Some(signature)
                    }) else {
                        continue;
                    };
                    PriorFailure {
                        head: receipt.head.clone(),
                        run: receipt.run_id,
                        completed: rerun.completed_time(),
                        attempt: rerun.run_attempt,
                    }
                }
                CI_BASE_SUSPECT_EVENT => {
                    let Some(suspect) =
                        CiBaseSuspectRecord::from_history_note(entry.note.as_deref())
                    else {
                        continue;
                    };
                    if names_other_pull_request(suspect.pull_request_numbers(), pr_number)
                        || suspect.check.as_deref() != Some(check)
                        || suspect.signature.as_deref() != Some(signature)
                    {
                        continue;
                    }
                    PriorFailure {
                        head: suspect.head.clone(),
                        run: suspect.run_id.value().copied(),
                        completed: suspect.completed_time(),
                        attempt: suspect.run_attempt.value().copied(),
                    }
                }
                _ => continue,
            };
            let (Some(prior_head), Some(prior_run)) = (prior.head.as_deref(), prior.run) else {
                continue;
            };
            if prior_head != head || prior_run != current_run {
                continue;
            }
            let Some(completed) = prior.completed else {
                continue;
            };
            if current_start < completed {
                continue;
            }
            // A rerun keeps the run identity and advances its attempt.
            // The numeric job id may be reassigned for the new attempt;
            // the workflow/job identity is already bound by `check`.
            let later_attempt = match prior.attempt {
                Some(prior_attempt) => current_attempt > prior_attempt,
                None => current_attempt > 1,
            };
            if later_attempt {
                return true;
            }
        }
    }
    false
}

/// Whether a note names PR numbers and none of them is `pr_number`.
fn names_other_pull_request(noted: impl Iterator<Item = u64>, pr_number: Option<u64>) -> bool {
    let noted = noted.collect::<Vec<_>>();
    !noted.is_empty() && pr_number.is_some_and(|pr_number| !noted.contains(&pr_number))
}

/// Surface the base-wide suspicion once per owning task and exact failure,
/// keyed by head, check and signature, even when the base advances.
/// This spends no repair reservation.
pub(super) fn record_base_suspect<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    tasks: &[String],
    evidence: &CiBaseSuspectRecord,
    handoff_id: Option<&str>,
) -> Result<(), OrbitError> {
    let note = evidence
        .to_history_note()
        .map_err(|error| OrbitError::Execution(error.to_string()))?;
    for task in tasks {
        if host
            .get_task_history(task)?
            .iter()
            .filter(|entry| entry.event == CI_BASE_SUSPECT_EVENT)
            .filter_map(|entry| CiBaseSuspectRecord::from_history_note(entry.note.as_deref()))
            .any(|prior| evidence.same_dedupe_identity(&prior))
        {
            continue;
        }
        record_check_history(
            host,
            std::slice::from_ref(task),
            handoff_id,
            CI_BASE_SUSPECT_EVENT,
            &note,
            HistoryWrite::Append,
        )?;
        tracing::warn!(task, evidence = %note, "base-suspect: waiting for conclusive same-check base and pull-request rerun evidence; no candidate repair");
    }
    Ok(())
}

/// Whether `check` passed on a base-branch push run at a commit from `base`
/// through `tip`, with no same-check failure on that commit or on `tip`.
/// `Ok(None)` is an unproven base: no such pass, or a red tip. A read the
/// provider refused is an `Err`, and proves nothing either.
pub(super) fn green_base_proof<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    base: &str,
    tip: &str,
    base_branch: &str,
    check: &str,
) -> Result<Option<GreenBaseProof>, String> {
    let branch = base_branch.strip_prefix("origin/").unwrap_or(base_branch);
    let read = |input: serde_json::Value| {
        host.run_private_vcs_operation(operations::CI_COMMIT_JOBS, input)
            .map_err(|error| error.to_string())
            .and_then(|response| {
                CiCommitJobsAnswer::decode_response(response)
                    .map(|answer| answer.jobs)
                    .ok_or_else(|| "the base jobs answer carried no job list".to_string())
            })
    };
    let ancestry = read(
        json!({"commit":base,"workspace_path":workspace,"latest_push_branch":branch,"base_push_tip":tip}),
    )?;
    let same_check = |job: &&CiCommitJobEvidence| jobs::job_label(job) == check;
    let passed = ancestry
        .iter()
        .filter(same_check)
        .filter(|job| {
            job.run_status.value() == Some(&CiJobStatus::Completed)
                && job.status.value() == Some(&CiJobStatus::Completed)
                && job.conclusion.value() == Some(&CiJobConclusion::Success)
        })
        .filter_map(|job| Some((job, job.head_sha.text()?)))
        .filter(|(_, sha)| {
            !ancestry
                .iter()
                .filter(same_check)
                .any(|other| other.head_sha.text() == Some(*sha) && jobs::unsuccessful(other))
        })
        .max_by_key(|(job, _)| job.completed_time);
    let Some((job, sha)) = passed else {
        return Ok(None);
    };
    let proof = GreenBaseProof {
        run_id: job.run_id.number(),
        base_sha: sha.to_string(),
        tip: tip.to_string(),
    };
    if sha != tip {
        let at_tip =
            read(json!({"commit":tip,"workspace_path":workspace,"latest_push_branch":branch}))?;
        if at_tip.iter().filter(same_check).any(jobs::unsuccessful) {
            return Ok(None);
        }
    }
    Ok(Some(proof))
}
