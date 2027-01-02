use orbit_common::OrbitError;
use orbit_store::contract::{JobRunOrder, JobRunQuery, TaskListFilter};
use orbit_types::task::{Task, TaskStatus};
use orbit_types::workflow::{self, JobRun, JobRunState};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::inherited::records_inherited_failure;
use super::pass_types::TASK_LEAF_SCAN;
use super::{PassReads, RepairAuthority, RepairObservation, Verdict};
use super::{
    plan_repair, repair_verdict, skip_detail_with_budget, start_inherited_refresh, start_repair,
};
use crate::app::run::AdoptionAuthority;
use crate::app::run::OUT_OF_RUN_AUTO_FIX_KEY;
use crate::app::run::read_run_state;
use crate::app::task;
use crate::app::task::metadata_task;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;

/// The task statuses a candidate may be in.
const CANDIDATE_STATUSES: [TaskStatus; 4] = [
    TaskStatus::Review,
    TaskStatus::Blocked,
    TaskStatus::Backlog,
    TaskStatus::InProgress,
];

/// The leaf a candidate's repair decides on, and the held successor it
/// stands in for.
pub(in crate::app::run::resume::pr_repair) struct RepairLeaf {
    pub(in crate::app::run::resume::pr_repair) run: JobRun,
    /// [ORB-36562] The task's newest own leaf when it is a held successor
    /// that stopped before it opened the task's pull request; `run` is then
    /// the newest own leaf that did.
    pub(in crate::app::run::resume::pr_repair) successor: Option<String>,
}

/// A delivery leaf a drain resumed to repair its pull request, while it is
/// pending or running. The repair's own facts come from the record on the run's
/// input, so one that record lacks is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveOutOfRunAutoFix {
    pub run_id: String,
    pub state: JobRunState,
    pub task_ids: BTreeSet<String>,
    pub pr_number: Option<String>,
    pub blocker: Option<String>,
    pub hold_code: Option<String>,
    pub head_sha: Option<String>,
    pub reason: Option<String>,
    pub source_run_id: Option<String>,
    pub drain_run_id: Option<String>,
}

/// Start an out-of-run auto-fix for each blocked Orbit pull request whose
/// task has no live run, at most `budget` of them, within `authority`.
/// Returns the repairs started and the candidates left alone, and the
/// pass's own error when it could not read its candidates. Never fails.
pub(crate) fn repair_out_of_run_pull_requests(
    rt: &Run,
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
    if rt.stored().is_write_free() {
        return json!({ "started": [], "skipped": [], "hold_reason": "write_free" });
    }
    let throttled = rt.host().resource_admission().throttle.is_some();
    let repair_authority = RepairAuthority {
        drain_run_id: Some(authority.drain_run_id),
        actor: Some(authority.drain_run_id),
        completion_done: authority.completion_done,
    };
    let tasks = {
        let _span = tracing::debug_span!("pr_repair_candidates").entered();
        // A repair needs a stopped, held or review-ended delivery. A leaf that
        // succeeded at review left its pull request unwatched; the task-status
        // intersection drops every delivered one. An `in-progress` task is a
        // candidate only behind a held successor ([`repair_leaf`]).
        let tasks = delivery_candidate_tasks(
            rt.stored(),
            vec![
                JobRunState::Failed,
                JobRunState::Timeout,
                JobRunState::Interrupted,
                JobRunState::Held,
                JobRunState::Success,
            ],
            CANDIDATE_STATUSES.to_vec(),
        );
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
        CANDIDATE_STATUSES.contains(&task.status) && task.github_pr_number().is_some()
    }) {
        match repair_leaf(rt.stored(), task) {
            Ok(Some(leaf)) if task.status != TaskStatus::InProgress || leaf.successor.is_some() => {
                leaves.push((
                    task.id.clone(),
                    task.github_pr_number().map(str::to_string),
                    leaf,
                ));
            }
            Ok(_) => {}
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
            .run
            .recency_at()
            .cmp(&left.run.recency_at())
            .then_with(|| left.run.run_id.cmp(&right.run.run_id))
            .then_with(|| left_task.cmp(right_task))
    });
    for (task_id, known_pr, leaf) in leaves {
        let run = &leaf.run;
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
            &leaf,
            task_id,
            &repair_authority,
            &mut reads,
            &mut observation,
            hold,
        ) {
            Verdict::Repair(repair) => match plan_repair(rt, run, *repair) {
                Verdict::Repair(repair) => start_repair(rt, run, &repair_authority, *repair),
                verdict => verdict,
            },
            Verdict::Refresh(refresh) => {
                start_inherited_refresh(rt, run, &repair_authority, *refresh)
            }
            verdict => verdict,
        };
        match verdict {
            Verdict::Ignore(..) | Verdict::Repair(_) | Verdict::Refresh(_) => {}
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

/// The tasks now in one of `statuses` that a `task_pr_pipeline` leaf in one
/// of `states` names. Task IDs are projected from those leaves before any
/// envelope is read, so unrelated task history costs no reads and old leaves
/// remain discoverable. The projection is fresh on each call, with no age
/// window or cache.
pub(in crate::app::run::resume::pr_repair) fn delivery_candidate_tasks(
    rt: &Stored,
    states: Vec<JobRunState>,
    statuses: Vec<TaskStatus>,
) -> Result<Vec<Task>, OrbitError> {
    let mut ids = rt.stores().jobs().job_run_task_ids(&JobRunQuery {
        job_id: Some(workflow::TASK_PR_PIPELINE_JOB.to_string()),
        states,
        include_steps: false,
        ..Default::default()
    })?;
    // Malformed bindings in an unrelated historical run cannot name a task,
    // and must not refuse the other candidates.
    ids.retain(|id| orbit_types::task::is_valid_orb_task_id(id));
    // Narrow by task state before reading envelopes: intersect the projected
    // ids with the bounded status population (answered from the generated
    // index alone) and request metadata for at most those ids. A worker reads
    // through its owner, which has no local index, so it keeps the keyed owner
    // read.
    if !rt.task().held_by_owner() {
        let open_filter = TaskListFilter {
            statuses: Some(statuses),
            ..TaskListFilter::default()
        };
        match task::task_candidate_keys(rt, &open_filter, usize::MAX)? {
            Some(keys) => {
                let open: std::collections::BTreeSet<String> =
                    keys.items.into_iter().map(|key| key.id).collect();
                ids.retain(|id| open.contains(id));
            }
            None => {
                // The index cannot serve this filter: read envelopes for the
                // open statuses only (the bounded side) and keep the projected
                // ones.
                let candidates = task::task_candidates(rt, &open_filter, usize::MAX)?;
                return Ok(candidates
                    .items
                    .into_iter()
                    .filter(|envelope| ids.contains(&envelope.id))
                    .map(metadata_task)
                    .collect());
            }
        }
    }
    task::list_task_metadata_for_ids(rt, &ids)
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
pub(in crate::app::run::resume::pr_repair) fn newest_own_delivery_leaf(
    rt: &Stored,
    task_id: &str,
) -> Result<Option<JobRun>, OrbitError> {
    Ok(own_delivery_leaves(rt, task_id)?.into_iter().next())
}

/// The leaf a repair of `task`'s pull request decides on: its newest own
/// delivery leaf. When that leaf held before it opened the task's recorded
/// pull request (a requeued successor refused at candidate resume, say) and
/// the task records a failure inherited from the base, nothing watches the
/// pull request: the newest own leaf that opened it stands in, and the
/// verdict routes only an inherited failure through it.
pub(in crate::app::run::resume::pr_repair) fn repair_leaf(
    rt: &Stored,
    task: &Task,
) -> Result<Option<RepairLeaf>, OrbitError> {
    let mut leaves = own_delivery_leaves(rt, &task.id)?.into_iter();
    let Some(newest) = leaves.next() else {
        return Ok(None);
    };
    let pr = task.github_pr_number();
    if newest.state != JobRunState::Held
        || pr.is_none()
        || opened_pull_request(rt, &newest, pr)?
        || !records_inherited_failure(&task::get_task_history(rt, &task.id)?)
    {
        return Ok(Some(RepairLeaf {
            run: newest,
            successor: None,
        }));
    }
    for older in leaves {
        if opened_pull_request(rt, &older, pr)? {
            return Ok(Some(RepairLeaf {
                run: older,
                successor: Some(newest.run_id),
            }));
        }
    }
    Ok(Some(RepairLeaf {
        run: newest,
        successor: None,
    }))
}

/// Whether `run`'s `pr_open` checkpoint opened pull request `pr`.
fn opened_pull_request(rt: &Stored, run: &JobRun, pr: Option<&str>) -> Result<bool, OrbitError> {
    Ok(read_run_state(rt, &run.run_id)?.is_some_and(|state| {
        state
            .pipeline
            .get("pr_open")
            .and_then(|opened| opened.get("pr_number"))
            .and_then(Value::as_str)
            == pr
    }))
}

/// `task_id`'s own `task_pr_pipeline` runs, newest first, among the last
/// [`TASK_LEAF_SCAN`] that name it.
fn own_delivery_leaves(rt: &Stored, task_id: &str) -> Result<Vec<JobRun>, OrbitError> {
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
        .filter(|run| {
            let carried = run.input.as_ref().map(carried_task_ids).unwrap_or_default();
            carried.len() == 1 && carried.contains(task_id)
        })
        .collect())
}

/// The out-of-run auto-fixes live now, for readiness: each pending or
/// running delivery leaf a drain resumed to repair its pull request.
pub(crate) fn live_out_of_run_auto_fixes(
    rt: &Stored,
) -> Result<Vec<LiveOutOfRunAutoFix>, OrbitError> {
    Ok(rt
        .stores()
        .jobs()
        .list_pending_or_running_job_runs(workflow::TASK_PR_PIPELINE_JOB)?
        .into_iter()
        .filter_map(|run| {
            let input = run.input.as_ref()?;
            let repair = input.get(OUT_OF_RUN_AUTO_FIX_KEY)?;
            let recorded = |field: &str| repair[field].as_str().map(str::to_string);
            Some(LiveOutOfRunAutoFix {
                run_id: run.run_id.clone(),
                state: run.state,
                task_ids: carried_task_ids(input),
                pr_number: recorded("pr_number"),
                blocker: recorded("blocker"),
                hold_code: recorded("hold_code"),
                head_sha: recorded("head_sha"),
                reason: recorded("reason"),
                source_run_id: recorded("source_run_id"),
                drain_run_id: recorded("drain_run_id"),
            })
        })
        .collect())
}
