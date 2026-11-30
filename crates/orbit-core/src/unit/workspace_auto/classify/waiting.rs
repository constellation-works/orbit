use orbit_store::contract::OwnerWaveCandidate;
use orbit_types::task::{
    NO_DIFF_EXPECTED_TAG, ReadinessWaiver, Task, TaskHistoryEntry, TaskPilotState, TaskStatus,
    task_readiness,
};
use orbit_types::workflow::DrainWaitingTask;
use serde_json::json;
use std::collections::BTreeSet;

use crate::OrbitRuntime;
use crate::application::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::stored::locks::lock_context_files_for_task;
use crate::unit::admission::{
    AdmissionSelection, BacklogSnapshot, BacklogTaskExclusion, ClaimHolders, PassError,
};

const ADMITTED_UNPREPARED: &str = "admitted_unprepared";

const DRAIN_ACTOR: &str = "drain";

/// How many excluded tasks one pass records; the total is recorded beside the
/// list so a truncated one still reads as truncated.
const EXCLUDED_BACKLOG_RECORDED: usize = 20;

/// An exclusion's reason code, as the drain records it.
pub(super) fn waiting_reason(reason: crate::unit::admission::BacklogTaskExclusionReason) -> String {
    orbit_common::protocol::serde_string_label(&reason).unwrap_or_else(|| "excluded".to_string())
}

pub(super) fn waiting_excluded(
    excluded: &[BacklogTaskExclusion],
    claim_holders: &ClaimHolders,
) -> Vec<DrainWaitingTask> {
    excluded
        .iter()
        .take(EXCLUDED_BACKLOG_RECORDED)
        .map(|entry| {
            let blocked_by = entry
                .conflicts
                .iter()
                .map(|conflict| conflict.locking_task_id.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            // [ORB-15514] The claim behind a lock wait, beside whatever else
            // the exclusion already says.
            let claims = claim_holders.detail_for(
                blocked_by
                    .iter()
                    .map(String::as_str)
                    .filter(|blocker| *blocker != entry.id),
            );
            DrainWaitingTask {
                task_id: entry.id.clone(),
                reason: Some(waiting_reason(entry.reason)),
                blocked_by,
                detail: match (entry.detail.clone(), claims) {
                    (Some(detail), Some(claims)) => Some(format!("{detail} {claims}")),
                    (detail, claims) => detail.or(claims),
                },
                findings: Vec::new(),
            }
        })
        .collect()
}

/// [ORB-15514] Pass the wave through the pull admission section. The wave
/// was chosen from a snapshot and its gates reserve only later, so without
/// this a pull grant could take an admitted footprint in between, or have
/// claimed one just before the snapshot that missed it. The section refuses
/// a candidate a live claim holds and makes every other admitted footprint
/// visible to pull grants before it ends.
pub(super) fn admit_through_section(
    runtime: &OrbitRuntime,
    action: &str,
    drain_run_id: Option<&str>,
    selection: &mut AdmissionSelection,
    snapshot: &BacklogSnapshot,
) -> Result<(), PassError> {
    let task_lookup = &snapshot.task_lookup;
    let workspace_root = runtime.paths().repo_root.as_path();
    let candidates = selection
        .selected
        .iter()
        .filter_map(|task_id| task_lookup.get(task_id))
        .map(|task| OwnerWaveCandidate {
            task_id: task.id.clone(),
            // [ORB-14247] No-diff work holds no lock, so it excludes no
            // overlapping pull either; the row still keeps the task itself.
            // Nor does a resumed published delivery, which takes its locks
            // only when it first edits.
            footprint: if task.tags.iter().any(|tag| tag == NO_DIFF_EXPECTED_TAG)
                || snapshot.published_resumes.contains_key(&task.id)
            {
                Vec::new()
            } else {
                lock_context_files_for_task(task, workspace_root, runtime.unlocked_context_paths())
            },
        })
        .collect::<Vec<_>>();
    let owner_machine = runtime
        .automation_machine_identity()
        .or(runtime.workspace_owner_machine_id());
    let admissions = runtime
        .stores()
        .task_coordination()
        .admit_owner_wave(&candidates, owner_machine)
        .map_err(|error| {
            PassError::store(
                action,
                "admit the wave through the admission section",
                error,
            )
        })?;
    let pilot = snapshot.footprint_pilots.state();
    let audit_run = drain_run_id.filter(|_| pilot == TaskPilotState::Off);
    for admission in admissions {
        let Some(task) = task_lookup.get(&admission.task_id) else {
            continue;
        };
        if let Some(holder) = admission.perf_lane_held_by.as_deref() {
            selection.refuse_perf_lane(task, holder);
            continue;
        }
        if let Some(claim) = admission.blocked_by {
            selection.refuse_claimed(
                task,
                &claim,
                workspace_root,
                runtime.unlocked_context_paths(),
                runtime.footprint_lock_modes(),
            );
            continue;
        }
        let Some((run_id, note)) = audit_run.and_then(|run_id| {
            unprepared_admission_note(task, pilot, run_id).map(|note| (run_id, note))
        }) else {
            continue;
        };
        // A retried selection of this task by the same drain keeps its first
        // history entry. Check and append under the same task write lock.
        runtime
            .with_task_write_locked(&task.id, || {
                let Some(row) = runtime.stores().tasks().get_task_row(&task.id, false)? else {
                    return Ok(());
                };
                if row.task.status != TaskStatus::Backlog
                    || row.history.iter().any(|entry| {
                        entry.event == ADMITTED_UNPREPARED
                            && entry
                                .note
                                .as_deref()
                                .and_then(|note| {
                                    serde_json::from_str::<serde_json::Value>(note).ok()
                                })
                                .is_some_and(|note| note["drain_run_id"] == run_id)
                    })
                {
                    return Ok(());
                }
                runtime.ensure_coordination_task_write_permitted()?;
                runtime.stores().task_records().update(
                    &task.id,
                    TaskRecordUpdateParams {
                        actor: DRAIN_ACTOR.to_string(),
                        append_history: vec![
                            TaskHistoryEntry::new(
                                chrono::Utc::now(),
                                DRAIN_ACTOR,
                                ADMITTED_UNPREPARED,
                            )
                            .with_note(Some(note)),
                        ],
                        expected_status: Some(vec![TaskStatus::Backlog]),
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
            .map_err(|error| PassError::store(action, "record unprepared admission", error))?;
    }
    Ok(())
}

fn unprepared_admission_note(task: &Task, pilot: TaskPilotState, run_id: &str) -> Option<String> {
    let waived: Vec<_> = task_readiness(task, pilot)?
        .gaps
        .into_iter()
        .filter(|gap| gap.waived_by == Some(ReadinessWaiver::PilotOff))
        .map(|gap| gap.code.as_str())
        .collect();
    (!waived.is_empty()).then(|| json!({ "drain_run_id": run_id, "waived": waived }).to_string())
}
