use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::TaskRow;
use orbit_types::identity::same_crew_family;
use orbit_types::task::{
    EpicHierarchyNode, Task, TaskReferenceIndex, TaskStatus, inherited_only_epic_roots,
    is_no_diff_expected, task_dependencies_ready_with_index,
};
use orbit_types::workflow::activity_job::Provider;
use orbit_types::workflow::{REVIEW_RUN_OPTION_SOURCE, ReviewAdmission, ReviewLayer, ShipMode};
use std::cell::LazyCell;
use std::collections::BTreeMap;

use super::exclusions::{
    browser_kit_exclusion, clears_complexity_gate, host_labels_exclusion, host_os_exclusion,
    human_crew_exclusion, inherited_only_epic_root_exclusion, no_drain_exclusion,
    pilot_finding_exclusion, pilot_hold_exclusion, pilot_preparation_exclusion,
    recovery_wait_exclusion, scheduled_exclusion, scheduled_exclusion_from_history,
};
use super::listing::active_pilot_preparations;
use super::ordering::task_root_id;
use super::population::admission_population;
use super::shared_base_repair;
use super::{
    BacklogSnapshot, BacklogTaskConflict, BacklogTaskExclusion, BacklogTaskExclusionReason,
    sort_tasks_for_automatic_dispatch,
};
use crate::app::automation::{FootprintPilots, expiring_frozen_batch_tasks};
use crate::app::review::{
    local_route_before_landing_conflict, local_route_before_pr_conflict,
    local_route_run_option_refusal,
};
use crate::app::run::PublishedResume;
use crate::app::run::{
    PrForgeCheck, published_resume, resolve_admitted_delivery_route, unset_crew_env,
};
use crate::app::task;
use crate::app::task::ci_sweep_resolution::{CiSweepResolution, repair_candidate};
use crate::app::task::pilot::pilot_admission_hold_from_row;
use crate::app::task::{AdmissionProviderPass, standing_baseline_hold_from_history};
use crate::runtime::Base;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::engine::crew::CrewAllowlist;
use crate::runtime::stored::locks::{
    active_task_lock_holders, lock_holder_index, task_lock_overlaps,
};
use crate::unit::admission::claim_holder::{self, ClaimHolders};
use crate::unit::admission::executor_order::owner_dispatch_order;
use crate::unit::admission::pass_error::PassError;
use crate::unit::admission::surface_reservation::{
    MAX_SURFACE_RESERVATIONS, SurfaceLockContext, reserves_surface, reserving_detail,
    withhold_reserved_surfaces,
};
use crate::unit::admission::unknown_footprint::footprint_waits;
use crate::unit::crew_pool::{self, AdmissionModelAccessPass, CapturedCrewPools};

/// Observation keeps the live launcher's recorded missing-source names;
/// without a live run, readiness judges the observing environment.
pub(super) enum BacklogReadMode<'a> {
    /// `prepared_rows` are backlog rows the pass already loaded while
    /// recording pilot handoffs. The snapshot does not read those bundles
    /// again. Discovery that did not preload passes `None` and records here.
    Admission {
        prepared_rows: Option<BTreeMap<String, Option<TaskRow>>>,
    },
    Observation {
        crew_env_unset: Option<&'a [orbit_types::workflow::CrewEnvUnset]>,
        /// The registry-global status index this read's caller already holds.
        shared_status: Option<&'a BTreeMap<String, TaskStatus>>,
    },
}

/// The ship mode an unattended drain delivers in.
///
/// [`crate::runtime::Base::automatic_delivery_ship_mode`]: the workspace binding's
/// mode, local when the workspace is unregistered. Readiness and doctor call
/// the same method.
pub(crate) fn workspace_ship_mode(runtime: &Base) -> ShipMode {
    runtime.automatic_delivery_ship_mode()
}

/// The drain's snapshot: admitted work is delivered in the workspace's ship
/// mode. `review` is the admitting run's captured review admission, when
/// there is one. `prepared_rows` are backlog rows the pass already loaded
/// while recording pilot handoffs; the snapshot does not read those bundles
/// again.
pub(crate) fn backlog_snapshot(
    runtime: &Run,
    action: &str,
    allowlist: Option<&CrewAllowlist>,
    pools: &CapturedCrewPools,
    review: Option<&ReviewAdmission>,
    prepared_rows: Option<BTreeMap<String, Option<TaskRow>>>,
) -> Result<BacklogSnapshot, PassError> {
    backlog_snapshot_in_mode(
        runtime,
        action,
        allowlist,
        pools,
        workspace_ship_mode(runtime.base()),
        review,
        BacklogReadMode::Admission { prepared_rows },
    )
}

/// The readiness projection's snapshot: identical selection and exclusion
/// rules, but its envelope selections observe the task population without a
/// commit-boundary section (see `population::admission_population`), so those
/// reads never queue behind — or hold up — a drain's task commits. Ancestor
/// and explicit-id loads still settle a pending commit first. Observation
/// only: nothing admission decides may consume this snapshot.
///
/// `shared_status` lets one aggregate read reuse the registry-global status
/// index across its workspaces instead of reading it once for each.
pub(crate) fn backlog_snapshot_observed(
    runtime: &Run,
    action: &str,
    allowlist: Option<&CrewAllowlist>,
    pools: &CapturedCrewPools,
    review: Option<&ReviewAdmission>,
    crew_env_unset: Option<&[orbit_types::workflow::CrewEnvUnset]>,
    shared_status: Option<&BTreeMap<String, TaskStatus>>,
) -> Result<BacklogSnapshot, PassError> {
    backlog_snapshot_in_mode(
        runtime,
        action,
        allowlist,
        pools,
        workspace_ship_mode(runtime.base()),
        review,
        BacklogReadMode::Observation {
            crew_env_unset,
            shared_status,
        },
    )
}

/// `mode` is the ship mode the admitted work will be delivered in; a task's
/// `delivery:<job>` selection is checked against it.
pub(super) fn backlog_snapshot_in_mode(
    runtime: &Run,
    action: &str,
    allowlist: Option<&CrewAllowlist>,
    pools: &CapturedCrewPools,
    mode: ShipMode,
    review: Option<&ReviewAdmission>,
    mut read_mode: BacklogReadMode<'_>,
) -> Result<BacklogSnapshot, PassError> {
    // One host outage query for every provider-hold check in this snapshot,
    // including the crew redraw. One lightweight row per backlog task feeds
    // the pilot, baseline and provider holds.
    let footprint_pilots = FootprintPilots::load(runtime.stored());
    let pilot = footprint_pilots.state();
    let _provider_pass = AdmissionProviderPass::enter(runtime.stored());
    let _model_access_pass = AdmissionModelAccessPass::enter();
    let prepared_rows = match &mut read_mode {
        BacklogReadMode::Admission { prepared_rows } => prepared_rows.take(),
        BacklogReadMode::Observation { .. } => None,
    };
    // The population is materialized once, by moving the selection into the
    // lookup. Everything below borrows from it: the backlog is a vector of
    // references and the snapshot hands back IDs.
    let mut task_lookup = admission_population(
        runtime.stored().stores().tasks(),
        matches!(read_mode, BacklogReadMode::Observation { .. }),
    )
    .map_err(|error| PassError::store(action, "list tasks", error))?;
    let pass_rows = super::pass_rows::prepare_pass_rows(
        runtime,
        action,
        matches!(read_mode, BacklogReadMode::Admission { .. }),
        &mut task_lookup,
        prepared_rows,
    )?;
    if matches!(read_mode, BacklogReadMode::Admission { .. }) {
        if task_lookup.values().any(repair_candidate)
            && let Some(resolution) = CiSweepResolution::load(runtime.stored())
                .map_err(|error| PassError::store(action, "load CI sweep base evidence", error))?
        {
            for task in task_lookup
                .values_mut()
                .filter(|task| repair_candidate(task))
            {
                if let Some(archived) = resolution
                    .archive_if_green(runtime.stored(), task, None)
                    .map_err(|error| {
                        PassError::store(action, "archive resolved CI repair", error)
                    })?
                {
                    *task = archived;
                }
            }
        }
        shared_base_repair::supersede_inactive_decisions(
            runtime.stored(),
            task_lookup.values_mut(),
        );
        task::archive_ended_act_request_holders(runtime.stored(), task_lookup.values_mut());
    }
    // One status projection per snapshot. It is the registry-global index,
    // not a re-read of `task_lookup`'s statuses (see `BacklogSnapshot`).
    let backlog_tasks = task_lookup
        .values()
        .filter(|task| task.status == TaskStatus::Backlog);
    let status_by_id = match read_mode {
        BacklogReadMode::Observation {
            shared_status: Some(shared),
            ..
        } if runtime.stored().task().reads_visible() => {
            let mut status_by_id = shared.clone();
            task::satisfy_completed_archived_dependencies(
                runtime.stored(),
                &mut status_by_id,
                backlog_tasks,
            );
            status_by_id
        }
        BacklogReadMode::Observation { .. } => {
            task::observe_dependency_status_index(runtime.stored(), backlog_tasks).map_err(
                |error| PassError::store(action, "load global task status projection", error),
            )?
        }
        BacklogReadMode::Admission { .. } => {
            task::dependency_status_index(runtime.stored(), backlog_tasks).map_err(|error| {
                PassError::store(action, "load global task status projection", error)
            })?
        }
    };
    let reference_index = TaskReferenceIndex::from_status_index(&status_by_id);
    let workspace_root = runtime.base().paths().repo_root.as_path();
    // Status-based holders omit `no-diff-expected` and apply the workspace's
    // unlocked-path policy. Ordinary claims retain the surface their admission
    // froze; known no-diff holders remain exempt from context locks.
    let unlocked = runtime.base().unlocked_context_paths();
    let lock_modes = runtime.base().footprint_lock_modes();
    let mut lock_holders = active_task_lock_holders(task_lookup.values(), workspace_root, unlocked);
    // A follower has no local leaf run, and the task population need not show
    // its frozen surface. Reservation expiry does not release that surface.
    // Readiness is an observation, so an unreadable claim ledger leaves its
    // claim-based conflicts unannotated. Admission must still fail closed
    // when it cannot establish the surfaces held by live claims.
    let claims = match read_mode {
        BacklogReadMode::Observation { .. } => ClaimHolders::read(runtime.stored()),
        BacklogReadMode::Admission { .. } => ClaimHolders::read_for_admission(runtime.stored())
            .map_err(|error| PassError::store(action, "read execution claims", error))?,
    };
    claims.extend_lock_holders(&mut lock_holders, &task_lookup);
    // `task_lookup` iterates in task-ID order rather than the store's
    // created-at order; `sort_tasks_for_automatic_dispatch` is a total order
    // ending in the task ID, so the dispatch sequence is unchanged.
    let mut backlog: Vec<&Task> = task_lookup
        .values()
        .filter(|task| {
            task.status == TaskStatus::Backlog
                && task_dependencies_ready_with_index(task, &status_by_id, &reference_index)
        })
        .collect();
    // [ORB-14624] A frozen batch about to pass its deadline would lose its
    // retry budget waiting in the queue. Ordering only: a store that cannot
    // be read leaves the ordinary order, never a failed pass.
    let expiring_batches = expiring_backlog_batches(runtime.stored(), &backlog);
    let executor_host_os = runtime
        .host()
        .executor_host_os_limits()
        .map_err(|error| PassError::store(action, "read executor host operating systems", error))?;
    // [ORB-17304] Within a band, work only the owner can run among the live
    // executors leads; without a census row of its own the order is
    // canonical.
    let dispatch_order = owner_dispatch_order(runtime.host(), &executor_host_os);
    sort_tasks_for_automatic_dispatch(&mut backlog, &expiring_batches, &dispatch_order);
    let mut excluded = Vec::new();
    // Operator work is never admitted, whatever else holds it, so a human
    // crew is the first reason a task reports.
    backlog.retain(|task| {
        let Some(exclusion) = human_crew_exclusion(runtime.host(), task) else {
            return true;
        };
        excluded.push(exclusion);
        false
    });
    // A `no-drain` task is never admitted automatically. Read every pass, so
    // removing the tag makes it eligible on the next pass. Explicit ship
    // (`listing.rs` with named task_ids) does not use this snapshot filter.
    backlog.retain(|task| {
        let hold = pass_rows
            .get(&task.id)
            .and_then(Option::as_ref)
            .map_or(task.hold.as_ref(), |row| row.task.hold.as_ref());
        let Some(exclusion) = no_drain_exclusion(task, hold) else {
            return true;
        };
        excluded.push(exclusion);
        false
    });
    // A task scheduled ahead waits for its time whatever else holds it, so
    // it reports `scheduled` first. Read every pass: the first pass after
    // the time admits it, and an edited `not_before` counts at the next.
    backlog.retain(|task| {
        let Some(exclusion) = pass_rows
            .get(&task.id)
            .and_then(Option::as_ref)
            .map(|row| scheduled_exclusion_from_history(task, &row.history))
            .unwrap_or_else(|| scheduled_exclusion(runtime.stored(), task))
        else {
            return true;
        };
        excluded.push(exclusion);
        false
    });
    backlog.retain(|task| {
        let hold = pass_rows
            .get(&task.id)
            .and_then(Option::as_ref)
            .map(|row| task::recovery_wait_in(runtime, task, &row.history, Utc::now()))
            .unwrap_or_else(|| task::recovery_wait(runtime, task));
        let Some(exclusion) = recovery_wait_exclusion(task, hold) else {
            return true;
        };
        excluded.push(exclusion);
        false
    });
    let pilot_preparations = active_pilot_preparations(runtime, action)?;
    backlog.retain(|task| {
        if !pilot_preparations.contains_key(&task.id) {
            return true;
        }
        excluded.push(pilot_preparation_exclusion(&task.id));
        false
    });
    // A root that declared no context of its own, while its descendants did,
    // inherits nothing now that epic execution is retired: it would take a slot
    // holding no reservation and race the very children that union covered.
    // Withheld here rather than at the conflict filter, which has no footprint
    // to weigh, and with a repair instruction because no later drain clears
    // it.
    {
        let inherited_only_roots =
            inherited_only_epic_roots(task_lookup.values().map(EpicHierarchyNode::from));
        backlog.retain(|task| {
            let Some(descendants) = inherited_only_roots.get(task.id.as_str()) else {
                return true;
            };
            excluded.push(inherited_only_epic_root_exclusion(&task.id, descendants));
            false
        });
    }
    let mut kept = Vec::with_capacity(backlog.len());
    for task in backlog {
        let exclusion = if let Some(row) = pass_rows.get(&task.id).and_then(Option::as_ref) {
            let hold = pilot_admission_hold_from_row(runtime.host(), row)
                .map_err(|error| PassError::store(action, "read pilot findings", error))?;
            pilot_hold_exclusion(runtime.stored(), task, hold)
        } else {
            pilot_finding_exclusion(runtime.host(), action, task)?
        };
        if let Some(exclusion) = exclusion {
            excluded.push(exclusion);
        } else {
            kept.push(task);
        }
    }
    backlog = kept;
    backlog.retain(|task| {
        if clears_complexity_gate(task, pilot) {
            return true;
        }
        excluded.push(BacklogTaskExclusion {
            id: task.id.clone(),
            reason: BacklogTaskExclusionReason::UnassessedComplexity,
            conflicts: Vec::new(),
            crew: None,
            detail: None,
        });
        false
    });
    // A selection the gate would refuse is withheld here instead: the task is
    // still `backlog` after a refused gate, so the drain would otherwise
    // dispatch it again, and fail again, on every pass. A task with no
    // `delivery:<job>` tag resolves to the default without a catalog read; the
    // checkout's remotes are read once, only if a task takes the PR route.
    let forge = PrForgeCheck::default();
    let mut routed_locally = std::collections::BTreeSet::new();
    backlog.retain(|task| {
        let (reason, error) = match resolve_admitted_delivery_route(
            runtime.host(),
            std::slice::from_ref(*task),
            mode,
            &forge,
        ) {
            Ok(route) => {
                if route.delivers_locally() {
                    routed_locally.insert(task.id.clone());
                }
                return true;
            }
            Err(error @ orbit_common::OrbitError::PrForgeRemoteMissing { .. }) => {
                (BacklogTaskExclusionReason::PrForgeRemoteMissing, error)
            }
            Err(error) => (BacklogTaskExclusionReason::DeliveryJobUnavailable, error),
        };
        excluded.push(BacklogTaskExclusion {
            id: task.id.clone(),
            reason,
            conflicts: Vec::new(),
            crew: None,
            detail: Some(error.to_string()),
        });
        false
    });
    // A task this host's OS cannot run is left for a host that can. Read every
    // pass, so a retagged backlog task is honoured at its next admission.
    backlog.retain(|task| {
        let Some(exclusion) = host_os_exclusion(runtime, task, &executor_host_os, pools, None)
        else {
            return true;
        };
        excluded.push(exclusion);
        false
    });
    // A task requiring a capability label this host lacks is left for a host
    // that carries it. Read every pass, so a relabelled task or host counts
    // at its next admission.
    backlog.retain(|task| {
        let Some(exclusion) = host_labels_exclusion(runtime.base(), task) else {
            return true;
        };
        excluded.push(exclusion);
        false
    });
    // A `ui` task is left for a host with a verified browser kit. The kit is
    // read once per pass, so one installed mid-window counts at the next.
    let kit_verified = runtime.host().browser_kit_verified();
    backlog.retain(|task| {
        let Some(exclusion) = browser_kit_exclusion(task, kit_verified) else {
            return true;
        };
        excluded.push(exclusion);
        false
    });
    // [ORB-14258] A task held for a red base waits until the command passes
    // on a new base tip; dispatching it would only fail the same command
    // again. Only the clock tick's recorded verdict is read here, never a
    // validation run [ORB-14739]. A hold that cannot be read is not one: the
    // delivery's own validation decides.
    backlog.retain(|task| {
        match pass_rows
            .get(&task.id)
            .and_then(Option::as_ref)
            .map(|row| Ok(standing_baseline_hold_from_history(task, &row.history)))
            .unwrap_or_else(|| task::standing_baseline_hold(runtime.stored(), task))
        {
            Ok(None) => true,
            Ok(Some(why)) => {
                excluded.push(BacklogTaskExclusion {
                    id: task.id.clone(),
                    reason: BacklogTaskExclusionReason::BaselineRedHold,
                    conflicts: Vec::new(),
                    crew: None,
                    detail: Some(why),
                });
                false
            }
            Err(error) => {
                tracing::warn!(task_id = %task.id, "could not read baseline red hold: {error}");
                true
            }
        }
    });
    // [ORB-32026] A task an Orbit upgrade refused waits while that upgrade
    // is still pending: starting it would only meet the same refusal and
    // spend an attempt of its readmission episode.
    backlog.retain(|task| {
        let history = match pass_rows.get(&task.id).and_then(Option::as_ref) {
            Some(row) => Ok(row.history.clone()),
            None => task::get_task_history(runtime.stored(), &task.id),
        };
        match history {
            Ok(history) => {
                match task::upgrade_readmission_deferral(
                    &runtime.base().paths().global_dir,
                    &history,
                ) {
                    None => true,
                    Some(why) => {
                        excluded.push(BacklogTaskExclusion {
                            id: task.id.clone(),
                            reason: BacklogTaskExclusionReason::UpgradePending,
                            conflicts: Vec::new(),
                            crew: None,
                            detail: Some(why),
                        });
                        false
                    }
                }
            }
            Err(error) => {
                tracing::warn!(task_id = %task.id, "could not read task history: {error}");
                true
            }
        }
    });
    // [ORB-14266] A task whose provider failure hold excludes every crew it
    // could run as waits out the backoff; one that leaves another crew is
    // admitted and drawn onto it. An unreadable hold is not one.
    backlog.retain(
        |task| match task::provider_backoff_deferral(runtime, task, pools) {
            Ok(None) => true,
            Ok(Some(why)) => {
                excluded.push(BacklogTaskExclusion {
                    id: task.id.clone(),
                    reason: BacklogTaskExclusionReason::ProviderBackoff,
                    conflicts: Vec::new(),
                    crew: None,
                    detail: Some(why),
                });
                false
            }
            Err(error) => {
                tracing::warn!(task_id = %task.id, "could not read provider failure hold: {error}");
                true
            }
        },
    );
    // [ORB-14697] A task every crew of which is at its provider's usage
    // limit on this host waits for the reading's reset; one with an
    // unlimited crew left is admitted and drawn onto it.
    // The readings are host-wide, so one read serves the whole pass, and a pass
    // with no backlog reads none.
    let provider_limit_gate =
        LazyCell::new(|| task::provider_limit_gate(runtime.host(), Utc::now()));
    backlog.retain(|task| {
        match task::provider_limit_deferral(runtime, task, pools, &provider_limit_gate) {
            Ok(None) => true,
            Ok(Some(why)) => {
                excluded.push(BacklogTaskExclusion {
                    id: task.id.clone(),
                    reason: BacklogTaskExclusionReason::ProviderLimit,
                    conflicts: Vec::new(),
                    crew: None,
                    detail: Some(why),
                });
                false
            }
            Err(error) => {
                tracing::warn!(task_id = %task.id, "could not read provider limits: {error}");
                true
            }
        }
    });
    // A done dependency whose commits have not reached the base would fail
    // worktree setup on every pass. Only admission refreshes a stale
    // tracking ref; an observation never touches the network.
    let dependency_repo_root = runtime.base().paths().repo_root.as_path();
    let dependency_base = runtime.base().workspace_base_branch().to_string();
    super::dependency_delivery::withhold_undelivered_dependencies(
        runtime,
        super::dependency_delivery::DependencyDeliveryContext {
            env: runtime.base().env(),
            repo_root: dependency_repo_root,
            base: &dependency_base,
            statuses: &status_by_id,
        },
        mode,
        matches!(read_mode, BacklogReadMode::Admission { .. }),
        &mut backlog,
        &mut excluded,
    );
    // [ORB-14168] A task that cleared the per-task gates would still fail
    // closed at local-route admission while `review.timing` is `before_pr` or
    // `before_landing` [ORB-14849]. Hold it here so the drain
    // does not spawn that delivery. Tasks already excluded above keep the
    // more specific reason. Turning the switch off (workspace overriding
    // global included) clears it. In either ship mode, only tasks that resolve
    // to local delivery would fail at local-route admission.
    // [ORB-16572] A layer the admitting run added with `--review` holds them
    // too: its children inherit it whatever the policy says.
    let policy = runtime.base().operation_policy();
    let run_option_layer = review
        .filter(|admission| admission.timing_source == REVIEW_RUN_OPTION_SOURCE)
        .and_then(|admission| ReviewLayer::from_timing(admission.timing));
    let local_route_review = if let Some(layer) = run_option_layer {
        Some((
            match layer {
                ReviewLayer::BeforePr => BacklogTaskExclusionReason::LocalRouteBeforePr,
                ReviewLayer::BeforeLanding => BacklogTaskExclusionReason::LocalRouteBeforeLanding,
            },
            local_route_run_option_refusal(layer),
        ))
    } else if policy.review_before_pr.value {
        Some((
            BacklogTaskExclusionReason::LocalRouteBeforePr,
            local_route_before_pr_conflict(policy.review_before_pr.source.label()),
        ))
    } else if policy.review_before_landing.value {
        Some((
            BacklogTaskExclusionReason::LocalRouteBeforeLanding,
            local_route_before_landing_conflict(policy.review_before_landing.source.label()),
        ))
    } else {
        None
    };
    if let Some((reason, detail)) = local_route_review
        && !routed_locally.is_empty()
    {
        backlog.retain(|task| {
            if !routed_locally.contains(&task.id) {
                return true;
            }
            excluded.push(BacklogTaskExclusion {
                id: task.id.clone(),
                reason,
                conflicts: Vec::new(),
                crew: None,
                detail: Some(detail.clone()),
            });
            false
        });
    }
    // Once the assessment gate has held back unprepared work, the crew filter
    // runs before scheduling exclusions so a task reports the reason an
    // operator can act on — reassign it, or run a drain that permits its crew
    // — or provide its missing env source — rather than a downstream lock
    // reason. Everything that survives keeps
    // its ordinary priority/age order.
    let crew_unset = match read_mode {
        BacklogReadMode::Observation {
            crew_env_unset: Some(unset),
            ..
        } => unset.to_vec(),
        BacklogReadMode::Observation {
            crew_env_unset: None,
            ..
        }
        | BacklogReadMode::Admission { .. } => unset_crew_env(runtime),
    };
    let has_muse = LazyCell::new(|| {
        runtime
            .host()
            .admission_crew_settings()
            .crews
            .values()
            .any(|crew| {
                crew.enabled
                    && Provider::parse(&crew.assignment.provider)
                        .is_ok_and(|provider| provider == Provider::Muse)
            })
    });
    // A fresh task has no run of its own, so only a live refusal recorded by
    // another task can hold or redraw it. The pass caches that workspace scan;
    // with no live refusal, fresh rows skip the per-row crew resolution.
    let live_muse_refusals = LazyCell::new(|| {
        crew_pool::pass_workspace_muse_model_refusals(runtime.stored())
            .is_ok_and(|refusals| !refusals.is_empty())
    });
    backlog.retain(|task| {
        let model_access_applies = *has_muse && (task.job_run_id.is_some() || *live_muse_refusals);
        if allowlist.is_none() && crew_unset.is_empty() && !model_access_applies {
            return true;
        }
        let resolution =
            crew_pool::auto_task_crew_candidates(runtime, task, pools, None, allowlist);
        if let Err(OrbitError::ProviderModelAccessHold(detail)) = &resolution {
            excluded.push(BacklogTaskExclusion {
                id: task.id.clone(),
                reason: BacklogTaskExclusionReason::ProviderModelAccessHold,
                conflicts: Vec::new(),
                crew: None,
                detail: Some(detail.clone()),
            });
            return false;
        }
        if let Ok((crews, _, _)) = &resolution {
            let candidates = crews
                .iter()
                .filter(|candidate| candidate.weight > 0)
                .collect::<Vec<_>>();
            let runnable = candidates.iter().any(|candidate| {
                allowlist.is_none_or(|allowed| allowed.permits(&candidate.crew))
                    && !crew_unset
                        .iter()
                        .any(|unset| same_crew_family(&unset.crew, &candidate.crew.name))
            });
            if runnable {
                return true;
            }
            // `crew_unset` holds one entry per base crew, so iterate it and
            // keep each entry any candidate matches: two pool members of one
            // family then name that crew once, not once per member.
            let missing = crew_unset
                .iter()
                .filter(|unset| {
                    candidates
                        .iter()
                        .any(|candidate| same_crew_family(&unset.crew, &candidate.crew.name))
                })
                .collect::<Vec<_>>();
            if !missing.is_empty() {
                excluded.push(BacklogTaskExclusion {
                    id: task.id.clone(),
                    reason: BacklogTaskExclusionReason::CrewEnvUnset,
                    conflicts: Vec::new(),
                    crew: Some(
                        missing
                            .iter()
                            .map(|unset| unset.crew.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    ),
                    detail: Some(
                        missing
                            .iter()
                            .map(|unset| unset.describe())
                            .collect::<Vec<_>>()
                            .join("; "),
                    ),
                });
                return false;
            }
        }
        if allowlist.is_none() {
            return true;
        }
        excluded.push(BacklogTaskExclusion {
            id: task.id.clone(),
            reason: BacklogTaskExclusionReason::CrewNotAllowed,
            conflicts: Vec::new(),
            crew: Some(match resolution {
                Ok((crews, _, _)) => crews
                    .into_iter()
                    .map(|candidate| candidate.crew.name)
                    .collect::<Vec<_>>()
                    .join(", "),
                Err(error) => format!("<unresolved: {error}>"),
            }),
            detail: None,
        });
        false
    });
    // A task resuming a preserved publication adopts its existing branch and
    // pull request before it edits anything, so it is not held behind other
    // tasks' locks on files its own published diff already changed. Only the
    // PR pipeline adopts one, so a drain shipping in another mode leaves it
    // to the ordinary lock check, as does a record that cannot be read.
    let published_resumes: BTreeMap<String, PublishedResume> = backlog
        .iter()
        .filter(|_| mode == ShipMode::Pr)
        .filter_map(|task| match published_resume(runtime, task) {
            Ok(resume) => resume.map(|resume| (task.id.clone(), resume)),
            Err(error) => {
                tracing::warn!(
                    "could not read {}'s preserved publication; it waits on its locks: {error}",
                    task.id
                );
                None
            }
        })
        .collect();
    // A no-diff claim holds no surface, but it still prevents a second
    // dispatch of its own task, independently of context-lock conflicts.
    backlog.retain(|task| {
        if !is_no_diff_expected(&task.tags) {
            return true;
        }
        let Some(claim) = claims.protecting_task_claim(&task.id) else {
            return true;
        };
        excluded.push(BacklogTaskExclusion {
            id: task.id.clone(),
            reason: BacklogTaskExclusionReason::ContextLockConflict,
            conflicts: task
                .context_files
                .iter()
                .map(|selector| BacklogTaskConflict {
                    requested_file: selector.clone(),
                    locking_task_id: task.id.clone(),
                })
                .collect(),
            crew: None,
            detail: Some(claim_holder::claim_detail(claim)),
        });
        false
    });
    if !lock_holders.is_empty() {
        let holder_index = lock_holder_index(&lock_holders);
        let direct_conflicts: BTreeMap<String, Vec<BacklogTaskConflict>> = backlog
            .iter()
            .filter(|task| !published_resumes.contains_key(&task.id))
            .filter_map(|task| {
                let conflicts =
                    task_lock_overlaps(task, &holder_index, workspace_root, unlocked, lock_modes);
                (!conflicts.is_empty()).then(|| (task.id.clone(), conflicts))
            })
            .collect();
        let mut root_trigger: BTreeMap<String, Vec<BacklogTaskConflict>> = BTreeMap::new();
        for task in &backlog {
            if let Some(conflicts) = direct_conflicts.get(&task.id) {
                let root_id = task_root_id(task, &task_lookup);
                root_trigger
                    .entry(root_id)
                    .or_insert_with(|| conflicts.clone());
            }
        }
        if !root_trigger.is_empty() {
            let mut kept = Vec::new();
            // [ORB-14310] Lock-blocked tasks that reserve their surface this
            // pass, in dispatch order: the backlog is still sorted here.
            let mut reserving = Vec::new();
            for task in backlog {
                let root_id = task_root_id(task, &task_lookup);
                if published_resumes.contains_key(&task.id) {
                    kept.push(task);
                } else if let Some(trigger_conflicts) = root_trigger.get(&root_id) {
                    let direct = direct_conflicts.contains_key(&task.id);
                    let reserves = direct
                        && reserving.len() < MAX_SURFACE_RESERVATIONS
                        && reserves_surface(task);
                    if reserves {
                        reserving.push(task);
                    }
                    excluded.push(BacklogTaskExclusion {
                        id: task.id.clone(),
                        reason: if direct {
                            BacklogTaskExclusionReason::ContextLockConflict
                        } else {
                            BacklogTaskExclusionReason::GroupMemberConflict
                        },
                        conflicts: direct_conflicts
                            .get(&task.id)
                            .cloned()
                            .unwrap_or_else(|| trigger_conflicts.clone()),
                        crew: None,
                        detail: reserves.then(reserving_detail),
                    });
                } else {
                    kept.push(task);
                }
            }
            // A multi-lock task would otherwise lose every race: each lock it
            // waits on is taken by lower-ranked work the moment it frees.
            backlog = withhold_reserved_surfaces(
                kept,
                &reserving,
                &published_resumes,
                &expiring_batches,
                &SurfaceLockContext {
                    workspace_root,
                    unlocked,
                    lock_modes,
                },
                &mut excluded,
            );
        }
    }
    // [ORB-23894] The work-start guard compares a task's whole canonical
    // context with every protecting claim's frozen footprint: unlocked paths
    // count there, and a published resume is not exempt. No-diff tasks
    // neither request nor hold another task's context lock. A
    // task it would refuse waits here, naming the claim, instead of being
    // admitted, failed at worktree setup and readmitted every pass.
    backlog.retain(|task| {
        let Some((claim, overlapping)) =
            claims.refusing_work_start(task, workspace_root, lock_modes, |holder| {
                task_lookup
                    .get(holder)
                    .is_some_and(|holder| is_no_diff_expected(&holder.tags))
            })
        else {
            return true;
        };
        excluded.push(BacklogTaskExclusion {
            id: task.id.clone(),
            reason: BacklogTaskExclusionReason::ContextLockConflict,
            conflicts: overlapping
                .into_iter()
                .map(|requested_file| BacklogTaskConflict {
                    requested_file,
                    locking_task_id: claim.task_id.clone(),
                })
                .collect(),
            crew: None,
            // Another task's claim is named from `blocked_by` where the wait
            // is reported; a claim on this task itself is named here.
            detail: (claim.task_id == task.id).then(|| claim_holder::claim_detail(claim)),
        });
        false
    });
    // [ORB-25510] A base repair held behind a red PR's recovery-widened lock,
    // while that PR waits for the same repair, is named as the cycle it is,
    // and the owner's admission pass raises one owner decision for it.
    let shared_base_waits = shared_base_repair::annotate_shared_base_repair_waits(
        runtime,
        &task_lookup,
        &mut excluded,
        lock_modes,
        matches!(read_mode, BacklogReadMode::Admission { .. }),
    );
    excluded.sort_by(|a, b| a.id.cmp(&b.id));
    let footprint_waits = footprint_waits(
        runtime.stored(),
        action,
        backlog.iter().copied(),
        Utc::now(),
        &footprint_pilots,
    )?;
    let admissible_leaves = backlog.into_iter().map(|task| task.id.clone()).collect();
    Ok(BacklogSnapshot {
        task_lookup,
        status_by_id,
        reference_index,
        admissible_leaves,
        excluded,
        lock_holders,
        remote_claims: claims.remote_claim_tasks(
            runtime
                .stored()
                .automation_machine_identity()
                .or(runtime.base().workspace_owner_machine_id()),
        ),
        expiring_batches,
        dispatch_order,
        footprint_pilots,
        footprint_waits,
        published_resumes,
        shared_base_waits,
    })
}

/// The backlog tasks whose frozen batch nears its deadline [ORB-14624].
pub(in crate::unit::admission) fn expiring_backlog_batches(
    runtime: &Stored,
    backlog: &[&Task],
) -> BTreeMap<String, DateTime<Utc>> {
    match expiring_frozen_batch_tasks(runtime, Utc::now()) {
        Ok(mut expiring) => {
            expiring.retain(|task_id, _| backlog.iter().any(|task| task.id == *task_id));
            expiring
        }
        Err(error) => {
            tracing::warn!(
                "could not read frozen batch deadlines; backlog keeps its ordinary order: {error}"
            );
            BTreeMap::new()
        }
    }
}
