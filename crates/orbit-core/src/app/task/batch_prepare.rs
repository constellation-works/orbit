//! The batch-selection skeleton shared by the escalation-triage and
//! finding-verification prepare steps: bounds, claim check, explicit and
//! automatic candidate selection, crew partitioning and the output
//! envelope. Each step keeps only its own filter, qualification and crew
//! draw, supplied here as hooks.

use orbit_common::OrbitError;
use orbit_engine::DispatchError;
use orbit_types::task::Task;
use orbit_types::workflow::automation::members::MemberAttempt;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::app::task;
use crate::app::task::TaskListFilter;
use crate::app::task::pilot::INSPECTION_PROOF_KEY;
use crate::app::task::pilot::{bounded_usize, string_array};
use crate::runtime::Run;

const DEFAULT_MAX_PARTITION_SIZE: usize = 5;

const HARD_MAX_PARTITION_SIZE: usize = 5;

const DEFAULT_MAX_TASKS: usize = 50;

const HARD_MAX_TASKS: usize = 500;

/// One candidate's fate from a caller's qualification hook.
pub(crate) enum Qualification<T> {
    Selected(T),
    Rejected(&'static str),
}

/// Candidates a prepare pass has already classified.
struct PreparedSelection<T> {
    selected: Vec<(Task, T)>,
    superseded: Vec<Value>,
    excluded: BTreeMap<&'static str, usize>,
}

/// Tasks live runs hold, by task ID, with the holding run IDs.
pub(crate) type HeldRuns = BTreeMap<String, BTreeSet<String>>;

/// Caller-supplied pieces of [`prepare_batch`] that are not hooks:
/// the claim and the source/workspace it resolved, the automatic filter,
/// reasons silently dropped in automatic mode, and extra output keys
/// inserted before `workspace_path` / before `task_count`.
pub(crate) struct BatchSpec {
    pub claim: Option<MemberAttempt>,
    pub source_revision: Option<String>,
    pub source: Value,
    pub workspace_path: PathBuf,
    pub automatic_filter: TaskListFilter,
    pub silent_reasons: &'static [&'static str],
    pub before_workspace: Vec<(&'static str, Value)>,
    pub before_task_count: Vec<(&'static str, Value)>,
}

/// The selection a loaded candidate is admitted against: whether the caller
/// named the tasks, the cap, and the reasons automatic mode drops silently.
#[derive(Clone, Copy)]
struct CandidateAdmission<'a> {
    explicit: bool,
    max_tasks: usize,
    silent_reasons: &'a [&'static str],
}

/// The hooks that carry [`prepare_batch`]'s per-step differences: `held`
/// is fetched where the copies fetched it, `keep_automatic` filters
/// automatic candidates after their task read, `qualify` decides one
/// candidate, `draw` returns its row and crew key, `skipped_detail` renders
/// a superseded detail, and `partition_extra` optionally adds one partition
/// key from the rows and its task IDs.
pub(crate) struct BatchHooks<H, K, Q, D, S, P> {
    pub held: H,
    pub keep_automatic: K,
    pub qualify: Q,
    pub draw: D,
    pub skipped_detail: S,
    pub partition_extra: P,
}

/// Classify one loaded candidate. The caller applies `max_tasks` before the
/// load in automatic mode; this still defers a qualifier that arrives after
/// the cap, which is how an explicit list that somehow exceeds it settles.
fn admit_loaded_candidate<T>(
    task: Task,
    admission: CandidateAdmission<'_>,
    held: &HeldRuns,
    qualify: &mut impl FnMut(&Task, &HeldRuns, bool) -> Result<Qualification<T>, OrbitError>,
    skipped_detail: &impl Fn(&str, Option<&BTreeSet<String>>) -> String,
    failed: &impl Fn(OrbitError) -> DispatchError,
    prepared: &mut PreparedSelection<T>,
) -> Result<(), DispatchError> {
    let CandidateAdmission {
        explicit,
        max_tasks,
        silent_reasons,
    } = admission;
    match qualify(&task, held, explicit).map_err(failed)? {
        Qualification::Selected(_) if prepared.selected.len() >= max_tasks => {
            *prepared
                .excluded
                .entry("deferred_by_max_tasks")
                .or_default() += 1;
        }
        Qualification::Selected(payload) => prepared.selected.push((task, payload)),
        Qualification::Rejected(reason) if explicit => prepared.superseded.push(json!({
            "task_id": task.id, "outcome": "superseded", "reason": reason,
            "status": task.status,
            "detail": skipped_detail(reason, held.get(&task.id)),
        })),
        Qualification::Rejected(reason) if silent_reasons.contains(&reason) => {}
        Qualification::Rejected(reason) => *prepared.excluded.entry(reason).or_default() += 1,
    }
    Ok(())
}

/// Run the shared batch-selection skeleton; [`BatchHooks`] carry the steps'
/// behavioural differences.
pub(crate) fn prepare_batch<T, H, K, Q, D, S, P>(
    runtime: &Run,
    action: &str,
    input: &Value,
    run_id: Option<&str>,
    spec: BatchSpec,
    hooks: BatchHooks<H, K, Q, D, S, P>,
) -> Result<Value, DispatchError>
where
    H: FnOnce(&Run) -> Result<HeldRuns, OrbitError>,
    K: Fn(&Task) -> bool,
    Q: FnMut(&Task, &HeldRuns, bool) -> Result<Qualification<T>, OrbitError>,
    D: FnMut(&Task, T) -> Result<(Value, String), OrbitError>,
    S: Fn(&str, Option<&BTreeSet<String>>) -> String,
    P: Fn(&[Value], &[String]) -> Option<(&'static str, Value)>,
{
    let BatchHooks {
        held,
        keep_automatic,
        mut qualify,
        mut draw,
        skipped_detail,
        partition_extra,
    } = hooks;
    let failed = |error: OrbitError| DispatchError::action_failed_from(action, &error);
    if let Some(claim) = &spec.claim
        && (spec.source_revision.as_deref() != Some(claim.member.source.commit.as_str())
            || input.get("task_ids") != Some(&json!(claim.task_ids())))
    {
        return Err(DispatchError::action_failed(
            action,
            "state-trigger source or task membership changed",
        ));
    }
    let bound = |field, default, max| bounded_usize(action, input, field, default, max);
    let max_partition_size = bound(
        "max_partition_size",
        DEFAULT_MAX_PARTITION_SIZE,
        HARD_MAX_PARTITION_SIZE,
    )?;
    let max_tasks = bound("max_tasks", DEFAULT_MAX_TASKS, HARD_MAX_TASKS)?;
    let explicit_task_ids = string_array(input, "task_ids", action)?;
    let explicit = !explicit_task_ids.is_empty();
    if explicit_task_ids.len() > max_tasks {
        return Err(DispatchError::action_failed(
            action,
            format!(
                "explicit selection names {} tasks, exceeding max_tasks {max_tasks}",
                explicit_task_ids.len()
            ),
        ));
    }

    // A retried prepare is not held by its own earlier checkpoint.
    let mut held = held(runtime).map_err(failed)?;
    if let Some(run_id) = run_id {
        held.retain(|_, holders| {
            holders.remove(run_id);
            !holders.is_empty()
        });
    }

    // An explicitly named task that no longer qualifies settles superseded
    // with its reason, so a claimed member is released rather than failed.
    let admission = CandidateAdmission {
        explicit,
        max_tasks,
        silent_reasons: spec.silent_reasons,
    };
    let mut prepared = PreparedSelection {
        selected: Vec::new(),
        superseded: Vec::new(),
        excluded: BTreeMap::new(),
    };
    if explicit {
        let mut seen = BTreeSet::new();
        for task_id in &explicit_task_ids {
            if !seen.insert(task_id.as_str()) {
                return Err(DispatchError::action_failed(
                    action,
                    format!("explicit task_ids contains duplicate {task_id}"),
                ));
            }
            let task = task::get_task(runtime.stored(), task_id).map_err(|error| {
                if matches!(error, OrbitError::NotFound { .. }) {
                    DispatchError::action_failed(
                        action,
                        format!("task {task_id} does not exist in the selected workspace"),
                    )
                } else {
                    failed(error)
                }
            })?;
            admit_loaded_candidate(
                task,
                admission,
                &held,
                &mut qualify,
                &skipped_detail,
                &failed,
                &mut prepared,
            )?;
        }
    } else {
        let mut envelopes =
            task::task_candidates(runtime.stored(), &spec.automatic_filter, usize::MAX)
                .map_err(&failed)?
                .items;
        // Oldest first, so a capped pass makes progress through them.
        // Full bodies stop once `max_tasks` are selected: the tail is never
        // hydrated or qualified, so it may include non-candidates.
        envelopes.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then(left.id.cmp(&right.id))
        });
        for envelope in envelopes {
            if prepared.selected.len() >= max_tasks {
                *prepared
                    .excluded
                    .entry("unexamined_after_max_tasks")
                    .or_default() += 1;
                continue;
            }
            let task = task::get_task(runtime.stored(), &envelope.id).map_err(&failed)?;
            if keep_automatic(&task) {
                admit_loaded_candidate(
                    task,
                    admission,
                    &held,
                    &mut qualify,
                    &skipped_detail,
                    &failed,
                    &mut prepared,
                )?;
            }
        }
    }
    let PreparedSelection {
        selected,
        superseded,
        excluded,
    } = prepared;

    // Every task's crew is drawn before any is dispatched, so its crew is
    // part of the prepared checkpoint the run records.
    let mut tasks = Vec::with_capacity(selected.len());
    let mut by_crew = BTreeMap::<String, Vec<String>>::new();
    for (task, payload) in selected {
        let (row, crew) = draw(&task, payload).map_err(failed)?;
        by_crew.entry(crew).or_default().push(task.id.clone());
        tasks.push(row);
    }
    let partitions = by_crew
        .iter()
        .flat_map(|(crew, ids)| {
            ids.chunks(max_partition_size)
                .map(move |chunk| (crew.clone(), chunk.to_vec()))
        })
        .enumerate()
        .map(|(partition_index, (crew, task_ids))| {
            let mut partition = json!({
                "partition_index": partition_index, "task_ids": task_ids, "crew": crew
            });
            if let Some((key, value)) = partition_extra(&tasks, &task_ids) {
                partition[key] = value;
            }
            partition
        })
        .collect::<Vec<_>>();
    let task_ids = tasks
        .iter()
        .map(|task| task["task_id"].clone())
        .collect::<Vec<_>>();

    // `shift_insert` places the callers' extra keys: before_workspace at
    // index 2 (after `mode`), before_task_count at the `task_count` slot,
    // which follows the six keys ahead of it plus any before_workspace keys.
    let mut output = json!({
        "state_automation": spec.claim,
        "mode": if explicit { "explicit" } else { "automatic" },
        "workspace_path": spec.workspace_path,
        "owner_machine": runtime.stored().automation_execution_location(),
        // Results of this run must carry the observed-revision proof.
        INSPECTION_PROOF_KEY: true,
        "source": spec.source,
        "task_count": task_ids.len(),
        "task_ids": task_ids,
        "tasks": tasks,
        "partition_size": max_partition_size,
        "partition_count": partitions.len(),
        "partitions": partitions,
        "excluded_by_reason": excluded,
        "superseded_during_preparation": superseded,
    });
    if let Some(map) = output.as_object_mut() {
        let extra = spec.before_workspace.len();
        for (index, (key, value)) in spec.before_workspace.into_iter().enumerate() {
            map.shift_insert(2 + index, key.into(), value);
        }
        for (index, (key, value)) in spec.before_task_count.into_iter().enumerate() {
            map.shift_insert(6 + extra + index, key.into(), value);
        }
    }
    Ok(output)
}

/// The `skipped_detail` arm both steps share: `{verb} by run {holders}`.
pub(crate) fn held_by_run_detail(verb: &str, holders: Option<&BTreeSet<String>>) -> String {
    let runs = holders
        .into_iter()
        .flatten()
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    format!("{verb} by run {runs}")
}
