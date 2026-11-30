//! Derived block-triage answers for a preserved candidate.
//!
//! Accepting an open finding is recorded outside the task specification, so
//! the same candidate stays resumable. A rewrite that would strand that
//! candidate says so when the request is read and discards it when answered.

use orbit_common::OrbitError;
use orbit_types::task::{
    ACCEPT_FINDINGS_ANSWER_ID, ArtifactManifestFileV2, DecisionAction, DecisionAnswer,
    DecisionGate, DecisionOption, DecisionRequest, DecisionRequestState, DecisionRiskTier, Task,
    TaskComment, TaskHistoryEntry,
};
use orbit_types::workflow::{FindingDisposition, REVIEW_REPORT_ARTIFACT, ReviewReport};

use crate::OrbitRuntime;
use crate::app::task;

/// Words the offer uses when answering the option discards the candidate.
const CANDIDATE_DISCARDED_PHRASE: &str = "candidate is discarded";

/// Offer acceptance of open findings, and say when a rewrite discards the
/// preserved candidate. Stored requests are unchanged.
pub(in crate::app::task) fn add_candidate_disposition_answers_with(
    rt: &OrbitRuntime,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    manifest: Option<&[ArtifactManifestFileV2]>,
    requests: &mut [DecisionRequest],
    observational: bool,
) -> Result<(), OrbitError> {
    for request in requests {
        if request.gate != DecisionGate::BlockTriage || request.state != DecisionRequestState::Open
        {
            continue;
        }
        for answer in &mut request.answers {
            let Some(rewrite) = answer
                .option
                .as_ref()
                .and_then(|option| option.rewrite.as_ref())
            else {
                continue;
            };
            if task::rewrite_strands_candidate_with(
                rt,
                task,
                Some(history),
                rewrite.description.as_deref(),
                rewrite.acceptance_criteria.as_deref(),
                observational,
            )? {
                disclose_discard(answer);
            }
        }
        if request
            .answers
            .iter()
            .any(|answer| answer.id == ACCEPT_FINDINGS_ANSWER_ID)
        {
            continue;
        }
        if !accept_findings_resumable_with(rt, task, history, comments, manifest, observational)? {
            continue;
        }
        request.answers.push(accept_findings_answer());
    }
    Ok(())
}

/// Open findings of the latest review that named any, from its settlement
/// or, when that settlement named none, from the review report.
pub(in crate::app::task) fn open_review_finding_lines(
    rt: &OrbitRuntime,
    task: &Task,
) -> Result<Vec<String>, OrbitError> {
    let history = task::get_task_history(rt, &task.id)?;
    let comments = task::get_task_comments(rt, &task.id)?;
    open_review_finding_lines_with(rt, task, &history, &comments, None, false)
}

fn open_review_finding_lines_with(
    rt: &OrbitRuntime,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    manifest: Option<&[ArtifactManifestFileV2]>,
    observational: bool,
) -> Result<Vec<String>, OrbitError> {
    let settlements = orbit_types::task::recorded_review_settlements(history, comments);
    if let Some((_, latest)) = settlements.last()
        && !latest.findings.is_empty()
    {
        return Ok(latest
            .findings
            .iter()
            .filter(|finding| finding.disposition == FindingDisposition::Open)
            .map(|finding| finding.line.clone())
            .collect());
    }
    review_report_open_lines_with(rt, &task.id, manifest, observational)
}

/// Whether accepting the open findings can resume `task`'s candidate.
/// A refusal to resume hides the offer; it does not fail the decision read.
fn accept_findings_resumable_with(
    rt: &OrbitRuntime,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    manifest: Option<&[ArtifactManifestFileV2]>,
    observational: bool,
) -> Result<bool, OrbitError> {
    if task::unsettled_run_with(rt, task, observational)?.is_some()
        || !task::preserved_candidate_bound_with(rt, task, Some(history), observational)?
    {
        return Ok(false);
    }
    if open_review_finding_lines_with(rt, task, history, comments, manifest, observational)?
        .is_empty()
    {
        return Ok(false);
    }
    match task::authenticate_published_backlog_return_with(rt, task, Some(history), observational) {
        Ok(_) => Ok(true),
        Err(OrbitError::InvalidInput(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

fn review_report_open_lines_with(
    rt: &OrbitRuntime,
    task_id: &str,
    manifest: Option<&[ArtifactManifestFileV2]>,
    observational: bool,
) -> Result<Vec<String>, OrbitError> {
    if manifest.is_some_and(|files| !files.iter().any(|file| file.path == REVIEW_REPORT_ARTIFACT)) {
        return Ok(Vec::new());
    }
    let artifact = if observational {
        task::observe_task_artifact(rt, task_id, REVIEW_REPORT_ARTIFACT)?
    } else {
        task::get_task_artifact(rt, task_id, REVIEW_REPORT_ARTIFACT)?
    };
    let Some(artifact) = artifact else {
        return Ok(Vec::new());
    };
    let Ok(report) = ReviewReport::parse(&artifact.content) else {
        return Ok(Vec::new());
    };
    Ok(report
        .findings
        .iter()
        .filter(|finding| finding.disposition == FindingDisposition::Open)
        .map(|finding| {
            format!(
                "`{}` [{}, open] {}",
                finding.id.trim(),
                finding.severity.trim(),
                finding.summary.trim()
            )
        })
        .collect())
}

fn disclose_discard(answer: &mut DecisionAnswer) {
    if !answer.label.contains(CANDIDATE_DISCARDED_PHRASE) {
        answer.label = format!("{} ({CANDIDATE_DISCARDED_PHRASE})", answer.label);
    }
    if !answer.consequence.contains(CANDIDATE_DISCARDED_PHRASE) {
        if !answer.consequence.is_empty() && !answer.consequence.ends_with('.') {
            answer.consequence.push('.');
        }
        answer
            .consequence
            .push_str(" The reviewed candidate is discarded.");
    }
}

fn accept_findings_answer() -> DecisionAnswer {
    let summary = "Accept the open findings and resume the reviewed candidate";
    DecisionAnswer {
        id: ACCEPT_FINDINGS_ANSWER_ID.into(),
        label: summary.into(),
        consequence:
            "The open findings are accepted; the description and acceptance criteria stay \
                      unchanged. The successor delivery validates this candidate; any fresh \
                      independent review follows its selected review policy, which may be off."
                .into(),
        risk_tier: DecisionRiskTier::Reversible,
        option: Some(DecisionOption {
            summary: summary.into(),
            rewrite: None,
            action: Some(DecisionAction::Requeue),
        }),
    }
}
