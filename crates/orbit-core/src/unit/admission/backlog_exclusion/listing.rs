use orbit_common::OrbitError;
use orbit_engine::DispatchError;
use orbit_store::contract::{ExecutionClaim, OwnerWaveCandidate};
use orbit_types::task::{
    EpicHierarchyNode, TaskPilotState, has_epic_tag, inherited_only_epic_roots, is_no_diff_expected,
};
use orbit_types::workflow::ShipMode;
use serde_json::Value;
use std::cell::LazyCell;
use std::collections::BTreeMap;

use super::exclusions::{
    browser_kit_exclusion, clears_complexity_gate, footprint_exclusion, host_labels_exclusion,
    host_os_exclusion, human_crew_exclusion, inherited_only_epic_root_exclusion,
    pilot_finding_exclusion, pilot_preparation_exclusion, recovery_wait_exclusion,
    scheduled_exclusion,
};
use super::snapshot::backlog_snapshot_in_mode;
use super::{
    BacklogTaskConflict, BacklogTaskExclusion, BacklogTaskExclusionReason, workspace_ship_mode,
};
use crate::app::automation::{FootprintPilots, active_task_pilot_preparations};
use crate::app::gc;
use crate::app::port::TaskWorkspaceAuto;
use crate::app::review::input_run_review_admission;
use crate::app::run::OPERATOR_READINESS_OVERRIDE_INPUT;
use crate::app::task;
use crate::app::task::TaskWorkspaceAutoPort;
use crate::app::task::ci_sweep_resolution::{CiSweepResolution, repair_candidate};
use crate::app::task::pilot::record_backlog_pilot_operator_handoffs;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::engine::crew::CrewAllowlist;
use crate::runtime::stored::locks::lock_context_files_for_task;
use crate::unit::admission::auto_admission::PERF_LANE_SELECTOR;
use crate::unit::admission::claim_holder::{ClaimHolders, claim_detail};
use crate::unit::admission::pass_error::PassError;
use crate::unit::admission::unknown_footprint::{FootprintGuard, FootprintWave, whole_tree_holder};
use crate::unit::crew_pool;

/// The claims currently protecting tasks and their frozen surfaces.
fn live_execution_claims(
    runtime: &Stored,
    action: &str,
) -> Result<Vec<ExecutionClaim>, DispatchError> {
    Ok(task::inspect_live_execution_claims(runtime)
        .map_err(|error| DispatchError::DeterministicActionFailed {
            action: action.to_string(),
            message: format!("read execution claims: {error}"),
        })?
        .into_iter()
        .map(|inspection| inspection.claim)
        .collect())
}

fn claim_lock_exclusion(
    runtime: &Base,
    task_id: String,
    footprint: &[String],
    claim: &ExecutionClaim,
) -> BacklogTaskExclusion {
    let conflicts = footprint
        .iter()
        .filter(|requested| {
            claim.footprint.iter().any(|held| {
                runtime
                    .footprint_lock_modes()
                    .selectors_block(requested, held)
            })
        })
        .map(|requested| BacklogTaskConflict {
            requested_file: requested.clone(),
            locking_task_id: claim.task_id.clone(),
        })
        .collect();
    BacklogTaskExclusion {
        id: task_id,
        reason: BacklogTaskExclusionReason::ContextLockConflict,
        conflicts,
        crew: None,
        detail: Some(claim_detail(claim)),
    }
}

fn perf_lane_exclusion(task_id: String, holder: &str) -> BacklogTaskExclusion {
    BacklogTaskExclusion {
        id: task_id,
        reason: BacklogTaskExclusionReason::PerfLaneBusy,
        conflicts: vec![BacklogTaskConflict {
            requested_file: PERF_LANE_SELECTOR.to_string(),
            locking_task_id: holder.to_string(),
        }],
        crew: None,
        detail: Some(orbit_types::task::perf_lane_detail(holder)),
    }
}

pub(crate) fn list_backlog_tasks(
    runtime: &Run,
    action: &str,
    input: &Value,
) -> Result<Value, DispatchError> {
    list_backlog_tasks_impl(runtime, action, input, false)
}

pub(crate) fn preview_named_backlog_tasks(
    runtime: &Run,
    input: &Value,
) -> Result<Value, DispatchError> {
    list_backlog_tasks_impl(runtime, "ship preflight", input, true)
}

fn list_backlog_tasks_impl(
    runtime: &Run,
    action: &str,
    input: &Value,
    preview: bool,
) -> Result<Value, DispatchError> {
    if !preview {
        gc::reclaim_worktrees_on_admission(runtime);
    }
    let max_tasks = input
        .get("max_tasks")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .min(500) as usize;
    let explicit_task_ids: Vec<String> = input
        .get("task_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let (mut tasks, excluded_entries) = if explicit_task_ids.is_empty() {
        // [ORB-12635] Discovery routes a crew-less task through its complexity
        // pool exactly as admission does. The run's frozen policy is reached
        // through the injected `run_id`, so this crew filter and
        // `install_auto_crew_admission` cannot disagree about which tasks an
        // allowlist permits; a direct call without a run reads the workspace's
        // current pools rather than falling back to the default crew chain.
        let pools =
            crew_pool::auto_crew_pools_for_input(runtime.host(), input).map_err(|error| {
                DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: error.to_string(),
                }
            })?;
        let mode = match input.get("mode").and_then(Value::as_str) {
            Some(mode) => ShipMode::parse(mode.trim()).map_err(|error| {
                DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: error.to_string(),
                }
            })?,
            None => workspace_ship_mode(runtime.base()),
        };
        let review = input_run_review_admission(runtime.stored(), input).map_err(|error| {
            DispatchError::DeterministicActionFailed {
                action: action.to_string(),
                message: error.to_string(),
            }
        })?;
        let mut snapshot = backlog_snapshot_in_mode(
            runtime,
            action,
            allowlist_from_input(runtime.host(), action, input)?.as_ref(),
            &pools,
            mode,
            review.as_ref(),
            super::snapshot::BacklogReadMode::Admission {
                prepared_rows: None,
            },
        )?;
        // [ORB-15191] A ship that fans out to more than one task holds work
        // with no footprint to the drain's rule: it waits for its pilot, or
        // goes alone. Other live leaves carrying tasks are the work in flight;
        // this run carries none yet.
        let live_tasks = TaskWorkspaceAuto(runtime.stored())
            .live_leaf_task_ids()
            .map_err(|error| DispatchError::DeterministicActionFailed {
                action: action.to_string(),
                message: format!("list live leaf runs: {error}"),
            })?;
        snapshot
            .include_tasks(runtime.stored(), &live_tasks, false)
            .map_err(|error| DispatchError::DeterministicActionFailed {
                action: action.to_string(),
                message: format!("read live leaf tasks: {error}"),
            })?;
        let mut wave = FootprintWave::new(FootprintGuard {
            pilot: snapshot.footprint_pilots.state(),
            enabled: max_tasks > 1,
            leaves_in_flight: !live_tasks.is_empty(),
            whole_tree_holder: whole_tree_holder(
                &live_tasks,
                &snapshot.task_lookup,
                snapshot.footprint_pilots.state(),
            ),
            waits: &snapshot.footprint_waits,
        });
        let mut shipped = Vec::new();
        for task_id in &snapshot.admissible_leaves {
            if shipped.len() >= max_tasks {
                break;
            }
            let Some(task) = snapshot.task_lookup.get(task_id) else {
                continue;
            };
            let edits = !lock_context_files_for_task(
                task,
                runtime.base().paths().repo_root.as_path(),
                runtime.base().unlocked_context_paths(),
            )
            .is_empty();
            match wave.awaiting(task).or_else(|| wave.check(task, edits)) {
                Some(deferred) => snapshot.excluded.push(footprint_exclusion(deferred)),
                None => {
                    wave.selected(task, edits);
                    shipped.push(task_id.clone());
                }
            }
        }
        snapshot.excluded.sort_by(|a, b| a.id.cmp(&b.id));
        // Nothing reads the lookup after this, so the shipped tasks move out
        // of it rather than being cloned; the rest is dropped with it.
        let tasks = shipped
            .iter()
            .filter_map(|task_id| snapshot.task_lookup.remove(task_id))
            .collect();
        (tasks, snapshot.excluded)
    } else {
        // Discovery records handoffs inside the admission snapshot. An
        // explicit ship never builds that snapshot, so it records here.
        if !preview {
            record_backlog_pilot_operator_handoffs(runtime.host()).map_err(|error| {
                DispatchError::DeterministicActionFailed {
                    action: action.into(),
                    message: format!("record pilot operator handoffs: {error}"),
                }
            })?;
        }
        let mut tasks = Vec::new();
        let mut excluded = Vec::new();
        // [ORB-12500] An override picks which task ships; it does not let a
        // task a live claim is already executing be dispatched beside itself.
        // Discovery reaches the same rule through the claim footprints
        // `backlog_snapshot` merges into its holders.
        let live_claims = live_execution_claims(runtime.stored(), action)?;
        let claimed_tasks = live_claims
            .iter()
            .map(|claim| claim.task_id.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let pilot_preparations = active_pilot_preparations(runtime, action)?;
        // The hierarchy the inherited-only diagnostic reads, materialized only
        // if an override actually names such a root: the explicit path is
        // deliberately a per-id load, and one selected ship should not pay for
        // a whole-workspace listing.
        // Built on first need and reused: the hierarchy read and walk cover
        // the whole workspace, so doing them per epic candidate is quadratic.
        let mut epic_roots: Option<BTreeMap<String, Vec<String>>> = None;
        let executor_host_os = runtime.host().executor_host_os_limits().map_err(|error| {
            DispatchError::DeterministicActionFailed {
                action: action.to_string(),
                message: format!("read executor host operating systems: {error}"),
            }
        })?;
        let pools =
            crew_pool::auto_crew_pools_for_input(runtime.host(), input).map_err(|error| {
                DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: error.to_string(),
                }
            })?;
        let kit_verified = runtime.host().browser_kit_verified();
        // An operator's explicit ship overrides the drain's readiness gates
        // (see `operator_override`); a drain child carrying task ids does not.
        let operator_override = input
            .get(OPERATOR_READINESS_OVERRIDE_INPUT)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let pilot = if preview || operator_override {
            TaskPilotState::Enabled
        } else {
            FootprintPilots::load(runtime.stored()).state()
        };
        let ci_resolution = LazyCell::new(|| CiSweepResolution::load(runtime.stored()));
        let selecting_run = LazyCell::new(|| {
            let run_id = input.get("run_id").and_then(Value::as_str)?;
            let run = runtime
                .stored()
                .stores()
                .jobs()
                .get_job_run(run_id)
                .ok()??;
            (run.job_id == orbit_types::workflow::TASK_AUTO_PIPELINE_JOB).then_some(run_id)
        });
        for task_id in &explicit_task_ids {
            let task = task::get_task(runtime.stored(), task_id).map_err(|err| {
                DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: format!("load task {task_id}: {err}"),
                }
            })?;
            if !preview && repair_candidate(&task) {
                let resolve_error = |error: &OrbitError| {
                    DispatchError::action_failed(action, format!("resolve CI repair: {error}"))
                };
                if let Some(resolution) = ci_resolution.as_ref().map_err(resolve_error)?
                    && resolution
                        .archive_if_green(runtime.stored(), &task, *selecting_run)
                        .map_err(|error| resolve_error(&error))?
                        .is_some()
                {
                    continue;
                }
            }
            if let Some(exclusion) = human_crew_exclusion(runtime.host(), &task) {
                excluded.push(exclusion);
                continue;
            }
            if let Some(exclusion) =
                recovery_wait_exclusion(&task, task::recovery_wait(runtime, &task))
            {
                excluded.push(exclusion);
                continue;
            }
            // Submission refused a scheduled task unless the operator's
            // override is on record; this catches a run resumed or replayed
            // after `not_before` was set.
            if !(preview && operator_override)
                && let Some(exclusion) = scheduled_exclusion(runtime.stored(), &task)
            {
                excluded.push(exclusion);
                continue;
            }
            if pilot_preparations.contains_key(&task.id) {
                excluded.push(pilot_preparation_exclusion(&task.id));
                continue;
            }
            let admitted_crew =
                crew_pool::admitted_task_crew_for_input(runtime.stored(), input, &task.id)
                    .map_err(|error| DispatchError::DeterministicActionFailed {
                        action: action.to_string(),
                        message: format!("read admitted task crew: {error}"),
                    })?;
            if let Some(exclusion) = host_os_exclusion(
                runtime,
                &task,
                &executor_host_os,
                &pools,
                admitted_crew.as_deref(),
            ) {
                excluded.push(exclusion);
                continue;
            }
            if let Some(exclusion) = host_labels_exclusion(runtime.base(), &task) {
                excluded.push(exclusion);
                continue;
            }
            if let Some(exclusion) = browser_kit_exclusion(&task, kit_verified) {
                excluded.push(exclusion);
                continue;
            }
            if claimed_tasks.contains(&task.id) {
                let conflicts = task
                    .context_files
                    .iter()
                    .map(|requested_file| BacklogTaskConflict {
                        requested_file: requested_file.clone(),
                        locking_task_id: task.id.clone(),
                    })
                    .collect();
                excluded.push(BacklogTaskExclusion {
                    id: task.id,
                    reason: BacklogTaskExclusionReason::ContextLockConflict,
                    conflicts,
                    crew: None,
                    detail: Some(
                        "A live execution claim holds this task. It settles or is deliberately \
                         recovered; it is never dispatched a second time."
                            .to_string(),
                    ),
                });
                continue;
            }
            // An override picks which task ships, not whether it may reserve
            // nothing: an inherited-only root is withheld here exactly as the
            // drain withholds it, and for the same reason; even an operator's
            // ship keeps this, since the gate's reservation refuses it on every
            // path. The cheap test is a superset of the rule — every
            // inherited-only root is tagged and undeclared — so it decides only
            // who pays for the hierarchy read, never who is withheld.
            if has_epic_tag(&task.tags) && task.context_files.is_empty() {
                if epic_roots.is_none() {
                    let workspace_tasks =
                        task::list_task_metadata(runtime.stored()).map_err(|err| {
                            DispatchError::DeterministicActionFailed {
                                action: action.to_string(),
                                message: format!("list tasks: {err}"),
                            }
                        })?;
                    let roots = inherited_only_epic_roots(
                        workspace_tasks.iter().map(EpicHierarchyNode::from),
                    )
                    .into_iter()
                    .map(|(root, descendants)| {
                        let descendants = descendants.into_iter().map(str::to_string).collect();
                        (root.to_string(), descendants)
                    })
                    .collect();
                    epic_roots = Some(roots);
                }
                if let Some(descendants) = epic_roots
                    .as_ref()
                    .and_then(|roots| roots.get(task.id.as_str()))
                {
                    let descendants: Vec<&str> = descendants.iter().map(String::as_str).collect();
                    excluded.push(inherited_only_epic_root_exclusion(&task.id, &descendants));
                    continue;
                }
            }
            if let Some(exclusion) = pilot_finding_exclusion(runtime.host(), action, &task)? {
                excluded.push(exclusion);
                continue;
            }
            // The submission preview leaves this overrideable readiness field
            // to the dispatch-time check: only a hold that no ship input can
            // clear (a pilot lock, human crew, claim conflict) refuses a
            // named request before a run exists.
            if !preview && !operator_override && !clears_complexity_gate(&task, pilot) {
                excluded.push(BacklogTaskExclusion {
                    id: task.id,
                    reason: BacklogTaskExclusionReason::UnassessedComplexity,
                    conflicts: Vec::new(),
                    crew: None,
                    detail: None,
                });
                continue;
            }
            tasks.push(task);
        }
        // [ORB-23894] Nor may an override start a task the work-start guard
        // would refuse for an execution claim over its whole context.
        // Known no-diff claim holders lock nothing for other
        // tasks; missing metadata does not exempt a frozen claim footprint.
        let holders = ClaimHolders::from_claims(&live_claims);
        let no_diff_holders = if live_claims.is_empty() || tasks.is_empty() {
            std::collections::BTreeSet::new()
        } else {
            runtime
                .stored()
                .stores()
                .tasks()
                .task_envelopes_for_ids(&claimed_tasks)
                .map_err(|error| DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: format!("read execution claim task metadata: {error}"),
                })?
                .into_iter()
                .filter(|task| is_no_diff_expected(&task.tags))
                .map(|task| task.id)
                .collect()
        };
        let workspace_root = runtime.base().paths().repo_root.as_path();
        tasks.retain(|task| {
            let Some((claim, overlapping)) = holders.refusing_work_start(
                task,
                workspace_root,
                runtime.base().footprint_lock_modes(),
                |holder| no_diff_holders.contains(holder),
            ) else {
                return true;
            };
            excluded.push(claim_lock_exclusion(
                runtime.base(),
                task.id.clone(),
                &overlapping,
                claim,
            ));
            false
        });
        // Explicit selection still takes the same admission section as an
        // automatic wave. A follower may claim an overlapping footprint while
        // the per-task checks above run; defer it before creating a leaf run.
        tasks.truncate(max_tasks);
        let candidates = tasks
            .iter()
            .map(|task| OwnerWaveCandidate {
                task_id: task.id.clone(),
                footprint: if is_no_diff_expected(&task.tags) {
                    Vec::new()
                } else {
                    lock_context_files_for_task(
                        task,
                        runtime.base().paths().repo_root.as_path(),
                        runtime.base().unlocked_context_paths(),
                    )
                },
            })
            .collect::<Vec<_>>();
        let admissions = if preview {
            Vec::new()
        } else {
            runtime
                .stored()
                .stores()
                .task_coordination()
                .admit_owner_wave(
                    &candidates,
                    runtime
                        .stored()
                        .automation_machine_identity()
                        .or(runtime.base().workspace_owner_machine_id()),
                )
                .map_err(|error| DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: format!("admit explicit tasks through the admission section: {error}"),
                })?
        };
        for admission in admissions {
            if let Some(holder) = admission.perf_lane_held_by.clone() {
                tasks.retain(|task| task.id != admission.task_id);
                excluded.push(perf_lane_exclusion(admission.task_id, &holder));
                continue;
            }
            let Some(claim) = admission.blocked_by else {
                continue;
            };
            let Some(candidate) = candidates
                .iter()
                .find(|candidate| candidate.task_id == admission.task_id)
            else {
                continue;
            };
            tasks.retain(|task| task.id != admission.task_id);
            excluded.push(claim_lock_exclusion(
                runtime.base(),
                admission.task_id,
                &candidate.footprint,
                &claim,
            ));
        }
        (tasks, excluded)
    };
    tasks.truncate(max_tasks);
    let ids: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
    let bundles: Vec<Vec<String>> = ids.iter().map(|task_id| vec![task_id.clone()]).collect();
    let task_objs: Vec<Value> = tasks
        .iter()
        .map(|t| {
            serde_json::json!({
                "id": t.id,
                "title": t.title,
                "type": t.task_type.to_string(),
                "priority": t.priority.to_string(),
                "context_files": t.context_files,
                "parent_id": t.parent_id(),
            })
        })
        .collect();
    let mut payload = serde_json::Map::new();
    payload.insert("task_count".to_string(), Value::from(task_objs.len()));
    payload.insert("task_ids".to_string(), serde_json::json!(ids));
    payload.insert("tasks".to_string(), serde_json::json!(task_objs));
    payload.insert("bundles".to_string(), serde_json::json!(bundles));
    // Keep this Rust serialization contract in sync with
    // crates/orbit-core/assets/activities/list_backlog_tasks.yaml.
    payload.insert(
        "excluded".to_string(),
        serde_json::to_value(excluded_entries).map_err(|err| {
            DispatchError::DeterministicActionFailed {
                action: action.to_string(),
                message: format!("serialize excluded backlog tasks: {err}"),
            }
        })?,
    );
    Ok(Value::Object(payload))
}

/// The run-scoped crew allowlist carried on a deterministic action's input
/// [ORB-11242]. Absent or empty means unrestricted.
pub(crate) fn allowlist_from_input(
    runtime: &Host,
    action: &str,
    input: &Value,
) -> Result<Option<CrewAllowlist>, DispatchError> {
    runtime.crew_allowlist_from_input(input).map_err(|error| {
        DispatchError::DeterministicActionFailed {
            action: action.to_string(),
            message: format!("resolve run crew allowlist: {error}"),
        }
    })
}

pub(super) fn active_pilot_preparations(
    runtime: &Run,
    action: &str,
) -> Result<BTreeMap<String, std::collections::BTreeSet<String>>, PassError> {
    active_task_pilot_preparations(runtime)
        .map_err(|error| PassError::store(action, "read active pilot preparations", error))
}
