//! Escalating a landing-branch failure that stays unfileable.
//!
//! Collection lists in `landing_evidence_incomplete` every landing-branch
//! failure whose evidence gaps outlasted the retry window. Deferring it again
//! would leave a red integration branch with no owner and a sweep that only
//! reports a note, so it is filed as a proposed "CI red, evidence incomplete"
//! task carrying the run URLs and the gaps, deduped per branch and workflow
//! against still-open tasks. It is not piloted: there is no diagnostic to
//! assess, and the task's first step is reading the run.

use orbit_common::OrbitError;
use orbit_types::task::{
    Task, TaskComplexity, TaskHistoryEntry, TaskPriority, TaskStatus, TaskType,
};
use orbit_types::workflow::{
    CiErrorOperation, CiErrorStage, CiEvidenceSnapshot, CiFailureRow, CiRetryableError,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::evidence::retryable_pipeline_error;
use super::fields::{scalar_text, text, truncate_bytes};
use super::filing::{
    CI_FAILURE_KEY_TAG_PREFIX, CI_FAILURE_SWEEP_TITLE_PREFIX, DESCRIPTION_LOG_BYTES,
    MAX_LISTED_RUNS,
};
use crate::app::task::TaskAddParams;
use crate::unit::crew_pool::CI_FAILURE_TAG;
use crate::unit::sweep_filing::duplicate_tasks::DuplicateTaskLookup;
use crate::unit::sweep_filing::{bounded_error, digest, is_open_ci_owner_status};

/// Tag marking a task filed without a diagnosis.
const EVIDENCE_INCOMPLETE_TAG: &str = "ci-evidence-incomplete";

/// Only repairs completed this recently suppress pre-repair incomplete runs.
const REPAIR_LOOKBACK_DAYS: i64 = 30;

/// File one task per landing branch and workflow in the snapshot's
/// `landing_evidence_incomplete`, unless a still-open task already carries
/// that identity's key or a recently completed repair covers every failing run
/// in the group. Returns one entry per identity: `filed`, `existing`, or
/// `repaired_pending_rerun`.
pub(super) fn file_landing_evidence_incomplete<L, F>(
    evidence: &CiEvidenceSnapshot,
    lookup: &L,
    audit: &Value,
    now: chrono::DateTime<chrono::Utc>,
    add_task: &mut F,
) -> Result<Vec<Value>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
    F: FnMut(TaskAddParams) -> Result<String, OrbitError>,
{
    let mut groups: BTreeMap<(String, String), Vec<&CiFailureRow>> = BTreeMap::new();
    for failure in evidence
        .landing_evidence_incomplete
        .as_deref()
        .unwrap_or_default()
    {
        groups
            .entry((
                text(failure.run.head_branch.as_deref()).to_owned(),
                text(failure.run.workflow.as_deref()).to_owned(),
            ))
            .or_default()
            .push(failure);
    }
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let lookup_error = |operation: CiErrorOperation, error: OrbitError| {
        retryable_pipeline_error(
            "task_creation",
            audit,
            vec![
                CiRetryableError::new(
                    CiErrorStage::Registration,
                    operation,
                    bounded_error(&error.to_string()),
                )
                .to_json(),
            ],
        )
    };
    let tasks = lookup
        .list_task_metadata()
        .map_err(|error| lookup_error(CiErrorOperation::FindEvidenceIncompleteOwner, error))?;
    let mut entries = Vec::new();
    for ((branch, workflow), failures) in groups {
        let failure_key = digest(&["ci-evidence-incomplete", &branch, &workflow]);
        let key_tag = format!("{CI_FAILURE_KEY_TAG_PREFIX}{failure_key}");
        let run_ids: Vec<_> = failures
            .iter()
            .filter_map(|failure| failure.run.run_id.present())
            .collect();
        let run_urls: Vec<_> = failures
            .iter()
            .filter_map(|failure| failure.run.url.present())
            .collect();
        let mut entry = json!({
            "failure_key": failure_key,
            "head_branch": branch,
            "workflow": workflow,
            "run_ids": run_ids,
            "run_urls": run_urls,
        });
        let existing = tasks.iter().find(|task| {
            is_open_ci_owner_status(task.status)
                && task.tags.iter().any(|tag| tag == CI_FAILURE_TAG)
                && task.tags.iter().any(|tag| tag == &key_tag)
        });
        if let Some(task) = existing {
            entry["task_id"] = json!(task.id);
            entry["outcome"] = json!("existing");
            entries.push(entry);
            continue;
        }
        let cutoff = now - chrono::Duration::days(REPAIR_LOOKBACK_DAYS);
        let repaired = recent_completed_repair(&tasks, &key_tag, cutoff, lookup)
            .map_err(|error| lookup_error(CiErrorOperation::FindEvidenceIncompleteOwner, error))?;
        if let Some((task, repaired_at)) = repaired
            && all_runs_strictly_before(&failures, repaired_at)
        {
            entry["task_id"] = json!(task.id);
            entry["outcome"] = json!("repaired_pending_rerun");
            entries.push(entry);
            continue;
        }
        let task_id = add_task(TaskAddParams {
            title: format!(
                "{CI_FAILURE_SWEEP_TITLE_PREFIX}CI red on {branch}, evidence incomplete: {workflow}"
            ),
            description: description(&branch, &workflow, &failures),
            acceptance_criteria: vec![
                format!(
                    "The failing command in `{workflow}` on `{branch}` is identified from the \
                     linked run log and repaired here, or a diagnosed CI-failure task owns it and \
                     this task closes as covered by it"
                ),
                "When the failing command is repaired here, the exact command or narrowest \
                 faithful local equivalent that failed is reproduced and then passes locally; when \
                 no local equivalent exists (a hosted-only failure or missing logs), the execution \
                 summary names the linked run and the evidence the repair rests on."
                    .to_string(),
            ],
            tags: vec![
                CI_FAILURE_TAG.to_string(),
                key_tag,
                EVIDENCE_INCOMPLETE_TAG.to_string(),
                "github-actions".to_string(),
            ],
            required_tools: Vec::new(),
            priority: TaskPriority::High,
            complexity: TaskComplexity::Medium,
            task_type: Some(TaskType::Bug),
            // Quarantined like every sweep filing; it carries no diagnosis a
            // pilot could assess, so an operator triages it from the run.
            status: Some(TaskStatus::Proposed),
            system_created: true,
            crew: None,
            ..TaskAddParams::default()
        })
        .map_err(|error| lookup_error(CiErrorOperation::TaskAdd, error))?;
        entry["task_id"] = json!(task_id);
        entry["outcome"] = json!("filed");
        entries.push(entry);
    }
    Ok(entries)
}

fn description(branch: &str, workflow: &str, failures: &[&CiFailureRow]) -> String {
    let sweeps = failures
        .iter()
        .filter_map(|failure| failure.consecutive_sweeps)
        .max()
        .unwrap_or_default();
    let mut description = format!(
        "CI on landing branch `{branch}` is red in workflow `{workflow}`, and the CI-failure \
         sweep could not collect evidence complete enough to file a diagnosed repair for \
         {sweeps} consecutive sweeps. Retrying was not closing the gap, so the sweep escalates \
         it here instead of deferring it again.\n\n## Failing runs\n\n"
    );
    for failure in failures.iter().take(MAX_LISTED_RUNS) {
        let job = failure
            .failed_jobs
            .as_deref()
            .and_then(|jobs| jobs.first())
            .and_then(|job| job.name.as_deref())
            .unwrap_or("-");
        let reported_head = {
            let event_head = text(failure.run.event_reported_head_sha.as_deref());
            if event_head.is_empty() {
                text(failure.reported_head_sha.as_deref())
            } else {
                event_head
            }
        };
        description.push_str(&format!(
            "- Run `{}`: {} (job `{job}`, event `{}`, reported head `{reported_head}`)\n",
            failure.run.run_id.display(),
            text(failure.run.url.as_deref()),
            text(failure.run.event.as_deref()),
        ));
    }
    if failures.len() > MAX_LISTED_RUNS {
        description.push_str(&format!(
            "- … and {} more run(s)\n",
            failures.len() - MAX_LISTED_RUNS
        ));
    }
    description.push_str("\n## Evidence gaps\n\n");
    for failure in failures.iter().take(MAX_LISTED_RUNS) {
        for gap in failure.evidence_gaps.iter().flatten() {
            description.push_str(&format!(
                "- `{}` (run `{}`, job `{}`, {} consecutive sweeps): {}\n",
                text(gap.operation.as_ref().map(CiErrorOperation::as_str)),
                scalar_text(gap.run_id.as_ref()),
                scalar_text(gap.job_id.as_ref()),
                gap.consecutive_sweeps
                    .map(|count| count.to_string())
                    .unwrap_or_default(),
                text(gap.message.as_deref()),
            ));
        }
    }
    if let Some(excerpt) = failures
        .iter()
        .map(|failure| text(failure.log_excerpt.as_deref()))
        .find(|excerpt| !excerpt.is_empty())
    {
        description.push_str(&format!(
            "\n## Partial log excerpt\n\n```\n{}\n```\n",
            truncate_bytes(excerpt, DESCRIPTION_LOG_BYTES)
        ));
    }
    description.push_str(
        "\n## Next step\n\nOpen the run URL and read the failed job's log to find the failing \
         command, then repair it. If a later sweep files that failure as its own diagnosed task, \
         close this one as covered by it.\n",
    );
    description
}

/// Most recently completed `Done` repair for `key_tag` within the lookback
/// window, ordered by its completion transition timestamp rather than
/// `task.updated_at`.
fn recent_completed_repair<'a, L>(
    tasks: &'a [Task],
    key_tag: &str,
    cutoff: chrono::DateTime<chrono::Utc>,
    lookup: &L,
) -> Result<Option<(&'a Task, chrono::DateTime<chrono::Utc>)>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    let mut best: Option<(&Task, chrono::DateTime<chrono::Utc>)> = None;
    for task in tasks.iter().filter(|task| {
        // Later writes only advance `updated_at`, so a stale metadata timestamp
        // conclusively places completion before `cutoff` without reading its
        // event log (which may be unreadable for expired tasks).
        task.status == TaskStatus::Done
            && task.updated_at >= cutoff
            && task.tags.iter().any(|tag| tag == CI_FAILURE_TAG)
            && task.tags.iter().any(|tag| tag == key_tag)
    }) {
        let history = lookup.get_task_history(&task.id)?;
        let Some(finished_at) = completed_at(&history) else {
            continue;
        };
        if finished_at < cutoff {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|(best_task, best_at)| (finished_at, &task.id) > (*best_at, &best_task.id))
        {
            best = Some((task, finished_at));
        }
    }
    Ok(best)
}

/// Timestamp of the latest transition into `Done`; later comments and metadata
/// edits move `updated_at` without changing when the repair completed.
fn completed_at(history: &[TaskHistoryEntry]) -> Option<chrono::DateTime<chrono::Utc>> {
    history
        .iter()
        .rev()
        .find(|entry| entry.to_status == Some(TaskStatus::Done))
        .map(|entry| entry.at)
}

fn all_runs_strictly_before(
    failures: &[&CiFailureRow],
    repaired_at: chrono::DateTime<chrono::Utc>,
) -> bool {
    !failures.is_empty()
        && failures.iter().all(|failure| {
            chrono::DateTime::parse_from_rfc3339(text(failure.run.created_at.as_deref()))
                .ok()
                .is_some_and(|created_at| created_at.with_timezone(&chrono::Utc) < repaired_at)
        })
}
