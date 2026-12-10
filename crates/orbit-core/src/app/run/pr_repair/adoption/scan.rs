use orbit_common::OrbitError;
use orbit_store::contract::{JobRunOrder, JobRunQuery, TaskListFilter};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{self, JobRun, JobRunState};
use serde_json::{Value, json};

use super::pass_types::TASK_LEAF_SCAN;
use super::{PassReads, RepairAuthority, RepairObservation, Verdict};
use super::{plan_repair, repair_verdict, skip_detail_with_budget, start_repair};
use crate::OrbitRuntime;
use crate::app::run::AdoptionAuthority;
use crate::app::run::OUT_OF_RUN_AUTO_FIX_KEY;
use crate::app::task;
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;

/// Start an out-of-run auto-fix for each blocked Orbit pull request whose
/// task has no live run, at most `budget` of them, within `authority`.
/// Returns the repairs started and the candidates left alone, and the
/// pass's own error when it could not read its candidates. Never fails.
pub(crate) fn repair_out_of_run_pull_requests(
    rt: &OrbitRuntime,
    authority: &AdoptionAuthority<'_>,
    budget: usize,
) -> Value {
    if !authority.auto_fix {
        return json!({
            "started": [],
            "skipped": [],
            "hold_reason": "auto_fix_not_granted",
            "detail": "this drain was not started with --auto-fix, so it repairs no pull \
                       request out of run",
        });
    }
    if rt.is_write_free() {
        return json!({ "started": [], "skipped": [], "hold_reason": "write_free" });
    }
    let throttled = rt.resource_admission().throttle.is_some();
    let repair_authority = RepairAuthority {
        drain_run_id: Some(authority.drain_run_id),
        actor: Some(authority.drain_run_id),
        completion_done: authority.completion_done,
    };
    let tasks = {
        let _span = tracing::debug_span!("pr_repair_candidates").entered();
        // A repair needs a stopped, held or review-ended delivery. Project task IDs
        // from all such leaves before reading envelopes, so unrelated task history
        // costs no reads and old stopped leaves remain discoverable. This
        // projection is fresh on each pass, with no age window or cache.
        let tasks = rt
            .stores()
            .jobs()
            .job_run_task_ids(&JobRunQuery {
                job_id: Some(workflow::TASK_PR_PIPELINE_JOB.to_string()),
                states: vec![
                    JobRunState::Failed,
                    JobRunState::Timeout,
                    JobRunState::Interrupted,
                    JobRunState::Held,
                    // A leaf that succeeded at review left its pull
                    // request unwatched; the task-status intersection
                    // below drops every delivered one.
                    JobRunState::Success,
                ],
                include_steps: false,
                ..Default::default()
            })
            .and_then(|mut ids| {
                // Malformed bindings in an unrelated historical run cannot
                // name a task, and must not refuse the other candidates.
                ids.retain(|id| orbit_types::task::is_valid_orb_task_id(id));
                // Narrow by task state before reading envelopes: only a
                // task now in review/blocked/backlog can be repaired, so
                // intersect the projected ids with that bounded status
                // population (answered from the generated index alone)
                // and request metadata for at most those ids. A worker
                // reads through its owner, which has no local index, so
                // it keeps the keyed owner read.
                if !rt.stored().task().held_by_owner() {
                    let open_filter = TaskListFilter {
                        statuses: Some(vec![
                            TaskStatus::Review,
                            TaskStatus::Blocked,
                            TaskStatus::Backlog,
                        ]),
                        ..TaskListFilter::default()
                    };
                    match task::task_candidate_keys(rt.stored(), &open_filter, usize::MAX) {
                        Ok(Some(keys)) => {
                            let open: std::collections::BTreeSet<String> =
                                keys.items.into_iter().map(|key| key.id).collect();
                            ids.retain(|id| open.contains(id));
                        }
                        Ok(None) => {
                            // The index cannot serve this filter: read
                            // envelopes for the open statuses only (the
                            // bounded side) and keep the projected ones.
                            let candidates =
                                task::task_candidates(rt.stored(), &open_filter, usize::MAX)?;
                            return Ok(candidates
                                .items
                                .into_iter()
                                .filter(|envelope| ids.contains(&envelope.id))
                                .map(crate::app::task::metadata_task)
                                .collect());
                        }
                        Err(error) => return Err(error),
                    }
                }
                task::list_task_metadata_for_ids(rt.stored(), &ids)
            });
        match tasks {
            Ok(tasks) => tasks,
            Err(error) => {
                tracing::warn!(
                    target: "orbit.core.drain",
                    error = %error,
                    "could not list tasks; this pass repairs no pull request",
                );
                return json!({
                    "started": [],
                    "skipped": [],
                    "pass_error": format!("list tasks: {error}"),
                });
            }
        }
    };
    let mut started = Vec::new();
    let mut skipped = Vec::new();
    let mut reads = PassReads::default();
    // Re-read the newest own leaf, including live and finished ones, so a
    // newer delivery supersedes the stopped leaf that nominated this task.
    let leaf_span = tracing::debug_span!("pr_repair_leaf_lookup").entered();
    let mut leaves = Vec::new();
    for task in tasks.iter().filter(|task| {
        matches!(
            task.status,
            TaskStatus::Review | TaskStatus::Blocked | TaskStatus::Backlog
        ) && task.github_pr_number().is_some()
    }) {
        match newest_own_delivery_leaf(rt.stored(), &task.id) {
            Ok(Some(run)) => leaves.push((
                task.id.clone(),
                task.github_pr_number().map(str::to_string),
                run,
            )),
            Ok(None) => {}
            Err(error) => {
                let observation = RepairObservation {
                    pr_number: task.github_pr_number().map(str::to_string),
                    ..RepairObservation::default()
                };
                push_repair_skip(
                    rt.stored(),
                    &mut skipped,
                    &task.id,
                    None,
                    &observation,
                    "store_unreadable",
                    &format!("read the task's delivery leaves: {error}"),
                );
            }
        }
    }
    drop(leaf_span);
    // Newest first, so a pass short of slots serves the freshest leaves.
    leaves.sort_by(|(left_task, _, left), (right_task, _, right)| {
        right
            .recency_at()
            .cmp(&left.recency_at())
            .then_with(|| left.run_id.cmp(&right.run_id))
            .then_with(|| left_task.cmp(right_task))
    });
    for (task_id, known_pr, run) in leaves {
        let task_id = task_id.as_str();
        let hold = if throttled {
            Some((
                "resource_throttled",
                "host resource pressure holds this pass",
            ))
        } else if started.len() >= budget {
            Some((
                "no_capacity",
                "no free leaf slot remains after adoption and earlier repairs",
            ))
        } else {
            None
        };
        let mut observation = RepairObservation {
            pr_number: known_pr,
            ..RepairObservation::default()
        };
        let verdict = match repair_verdict(
            rt.host(),
            &run,
            task_id,
            &repair_authority,
            &mut reads,
            &mut observation,
            hold,
        ) {
            Verdict::Repair(repair) => match plan_repair(rt, &run, *repair, &mut reads) {
                Verdict::Repair(repair) => start_repair(rt, &run, &repair_authority, *repair),
                verdict => verdict,
            },
            verdict => verdict,
        };
        match verdict {
            Verdict::Ignore(..) | Verdict::Repair(_) => {}
            Verdict::Started(entry) => started.push(entry),
            Verdict::Skip(reason, detail) => push_repair_skip(
                rt.stored(),
                &mut skipped,
                task_id,
                Some(&run.run_id),
                &observation,
                reason,
                &detail,
            ),
        }
    }
    json!({ "started": started, "skipped": skipped })
}

fn push_repair_skip(
    rt: &Stored,
    skipped: &mut Vec<Value>,
    task_id: &str,
    source_run_id: Option<&str>,
    observation: &RepairObservation,
    reason: &str,
    detail: &str,
) {
    let detail = skip_detail_with_budget(rt, task_id, observation, reason, detail);
    tracing::debug!(
        target: "orbit.core.drain",
        run_id = source_run_id,
        task_id = %task_id,
        reason,
        detail = %detail,
        "drain left a task's pull request to its own delivery",
    );
    skipped.push(json!({
        "task_id": task_id,
        "source_run_id": source_run_id,
        "pr_number": observation.pr_number,
        "blocker": observation.blocker,
        "hold_code": observation.hold_code,
        "reason": reason,
        "detail": detail,
    }));
}

/// The newest `task_pr_pipeline` run that carries only `task_id`, whatever
/// its state: a later finished run speaks for the task, so the verdict
/// never resumes an older stopped one.
pub(in crate::app::run::pr_repair) fn newest_own_delivery_leaf(
    rt: &Stored,
    task_id: &str,
) -> Result<Option<JobRun>, OrbitError> {
    Ok(rt
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            job_id: Some(workflow::TASK_PR_PIPELINE_JOB.to_string()),
            task_id: Some(task_id.to_string()),
            order_by: JobRunOrder::Recency,
            limit: Some(TASK_LEAF_SCAN),
            include_steps: false,
            ..JobRunQuery::default()
        })?
        .into_iter()
        .find(|run| {
            let carried = run.input.as_ref().map(carried_task_ids).unwrap_or_default();
            carried.len() == 1 && carried.contains(task_id)
        }))
}

/// The out-of-run auto-fixes live now, for readiness: each pending or
/// running delivery leaf a drain resumed to repair its pull request.
pub(crate) fn live_out_of_run_auto_fixes(rt: &Stored) -> Result<Vec<Value>, OrbitError> {
    Ok(rt
        .stores()
        .jobs()
        .list_pending_or_running_job_runs(workflow::TASK_PR_PIPELINE_JOB)?
        .into_iter()
        .filter_map(|run| {
            let input = run.input.as_ref()?;
            let repair = input.get(OUT_OF_RUN_AUTO_FIX_KEY)?;
            Some(json!({
                "run_id": run.run_id,
                "state": run.state,
                "task_ids": carried_task_ids(input),
                "pr_number": repair["pr_number"],
                "blocker": repair["blocker"],
                "hold_code": repair.get("hold_code").cloned().unwrap_or(Value::Null),
                "head_sha": repair["head_sha"],
                "reason": repair.get("reason").cloned().unwrap_or(Value::Null),
                "source_run_id": repair["source_run_id"],
                "drain_run_id": repair["drain_run_id"],
            }))
        })
        .collect())
}
