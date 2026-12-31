//! The records a verified merge writes beside the task's close.

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{Task, TaskHistoryEntry, TaskRelation, TaskRelationType};
use orbit_types::workflow::{
    ObservedEvidence, PostDeployRecord, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UnmetCriteriaReport,
};
use std::collections::BTreeSet;

use crate::app::task::{self, SYSTEM_ACTOR_LABEL, TaskAddOptions, TaskAddParams};
use crate::runtime::Run;
use crate::runtime::task_pr_forge::MergedPullRequest;

pub(super) fn close_records(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    merge: &MergedPullRequest,
    evidence: &[ObservedEvidence],
    hold: Option<String>,
) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
    let settlement = UnmetCriteriaReport::settle_unmet(history, evidence);
    let mut indices = BTreeSet::new();
    let mut unreadable = false;
    if let Some(remaining) = settlement.remaining {
        indices.extend(
            remaining
                .criteria
                .iter()
                .map(|criterion| criterion.criterion),
        );
    } else if settlement.hold.is_some() {
        unreadable = true;
        indices.extend(1..=task.acceptance_criteria.len());
    }
    match PostDeployRecord::read(history) {
        Ok(Some(owed)) => indices.extend(owed.outstanding()),
        Ok(None) => {}
        Err(_) => {
            unreadable = true;
            indices.extend(1..=task.acceptance_criteria.len());
        }
    }

    let record = |event, note| {
        TaskHistoryEntry::new(chrono::Utc::now(), SYSTEM_ACTOR_LABEL, event).with_note(Some(note))
    };
    let mut history = Vec::new();
    if let Some(met) = settlement.met {
        history.push(record(UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, met.note()));
    }
    if let Some(hold) = hold {
        history.push(record(
            "merged_past_hold",
            serde_json::json!({
                "pull_request": merge.pull.number,
                "head": merge.head_sha,
                "merge_commit": merge.merge_commit,
                "hold": hold,
                "message": "merged past the hold",
            })
            .to_string(),
        ));
    }
    let key = format!("merge-close:{}:{}", task.id, merge.merge_commit);
    if let Some(follow_up) = rt.stored().stores().tasks().automation_task_for_key(&key)? {
        history.push(record("merged_delivery_follow_up", follow_up.id));
    } else if unreadable || !indices.is_empty() {
        let mut acceptance_criteria: Vec<_> = indices
            .iter()
            .map(|index| {
                task.acceptance_criteria
                    .get(index.saturating_sub(1))
                    .cloned()
                    .unwrap_or_else(|| {
                        format!("Verify acceptance criterion {index} of {}", task.id)
                    })
            })
            .collect();
        if unreadable {
            acceptance_criteria.push(
                "Resolve the unreadable criteria record in the original task's history.".into(),
            );
        }
        let digest = sha256_hex(key.as_bytes());
        let (follow_up, _) = task::add_task_with_options(
            rt,
            TaskAddParams {
                title: format!("Complete acceptance criteria for {}", task.id),
                description: format!(
                    "Pull request #{} merged at head {}. Verify the criteria still owed by {}.",
                    merge.pull.number, merge.head_sha, task.id
                ),
                acceptance_criteria,
                relations: vec![TaskRelation {
                    target: task.id.clone(),
                    relation_type: TaskRelationType::SpawnedFrom,
                    regression: None,
                }],
                status: Some(orbit_types::task::TaskStatus::Proposed),
                system_created: true,
                ..Default::default()
            },
            TaskAddOptions {
                action_key: Some(&key),
                request_digest: Some(&digest),
                ..Default::default()
            },
        )?;
        history.push(record("merged_delivery_follow_up", follow_up.id));
    }
    Ok(history)
}
