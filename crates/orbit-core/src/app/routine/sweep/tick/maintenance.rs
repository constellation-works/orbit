//! Maintenance around work admission: what runs before the host-shutdown hold
//! and what follows scheduling.

use orbit_automation::routines::sweep::{PassTimer, SweepStep};
use std::collections::BTreeSet;
use std::path::Path;

use super::TickScope;
use crate::app::notice::run_notice_closure_tick;
use crate::app::resident;
use crate::app::review::run_review_evidence_fulfilment_tick;
use crate::app::routine::loader::{DiscoveredWorkspaces, RoutineLoadError};
use crate::app::routine::sweep::{ExternalMergeSweepReport, provider_usage, workspaces};
use crate::app::run::KeeperDecision;
use crate::app::run::auto_resume_forge_held_runs;
use crate::app::run::auto_resume_upgrade_interrupted_runs;
use crate::app::run::run_standing_drain_keeper_tick;
use crate::app::run::wake_parked_job_runs;
use crate::app::task;
use crate::app::task::TaskRecords;
use crate::unit::backlog_forecast::submit_due_backlog_forecast;
use crate::unit::pull_drain;

/// What pre-admission maintenance reports back to the pass.
#[derive(Default)]
pub(super) struct PreAdmissionReport {
    pub(super) clock_env_loaded: Vec<String>,
    pub(super) external_merge_settlements: Vec<ExternalMergeSweepReport>,
}

/// Maintenance that starts no work, so it also runs during an admission hold.
/// Reads discovery, the tick deadline and dry-run mode; credential and
/// lease-lifetime sweeps happen here, and the external-merge settlements it
/// makes are returned for the outcome. Skips and load errors update in place.
pub(super) fn run_pre_admission_maintenance(
    env: &orbit_common::Env,
    global_root: &Path,
    scope: TickScope,
    discovered: &mut DiscoveredWorkspaces,
    skipped_workspaces: &mut BTreeSet<String>,
    load_errors: &mut Vec<RoutineLoadError>,
    timer: &mut PassTimer,
) -> PreAdmissionReport {
    let TickScope {
        deadline,
        now_utc,
        dry_run,
    } = scope;
    let mut report = PreAdmissionReport::default();
    if dry_run {
        return report;
    }

    // [ORB-13892] A follower's recorded pull settlements are retried here,
    // so one that missed its owner — a forced release while the owner was
    // down, a leaf whose worker died — reaches it without a new drain once
    // the leaf's worker and its drain are gone. Delivery starts nothing, so
    // a pending host shutdown does not hold it.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter().chain(&discovered.replicas),
        deadline,
        skipped_workspaces,
        None,
        (&mut *timer, SweepStep::PullSettlements),
        |workspace, runtime| {
            workspaces::deliver_recorded_pull_settlements(workspace, runtime);
            // After delivery, so a leaf whose claim just settled is not
            // reported as live.
            pull_drain::report_live_claimed_leaves(runtime, now_utc);
            Ok(())
        },
    );

    // Lifetime maintenance starts no work and must also run during an
    // admission hold. Load the clock credentials before checking the forge or
    // reading provider usage.
    report.clock_env_loaded = timer.time(SweepStep::ClockEnv, None, || {
        workspaces::load_clock_env_for(env, global_root, discovered, load_errors)
    });
    timer.time(SweepStep::ProviderUsage, None, || {
        provider_usage::refresh_direct_provider_usage(global_root, discovered, now_utc, deadline);
    });

    // Settle owner tasks whose delivery PR merged outside Orbit. Runs after
    // the clock environment loads so forge credentials are available, and
    // before the host-shutdown hold: settlement starts no work. Only owner
    // entries settle; replicas are followers. A forge or store failure logs
    // and skips that workspace without failing routines or auto-tasks.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped_workspaces,
        Some("sweep.external_merge_settlement_failed"),
        (&mut *timer, SweepStep::ExternalMerges),
        |workspace, runtime| {
            if let Err(error) = runtime
                .stored()
                .stores()
                .task_records()
                .repair_search(Some(deadline))
            {
                tracing::warn!(workspace = %workspace.name, %error, "search repair pass failed");
            }
            let settled = task::settle_externally_merged_tasks(runtime)?;
            report
                .external_merge_settlements
                .extend(
                    settled
                        .into_iter()
                        .map(|settlement| ExternalMergeSweepReport {
                            task_id: settlement.task_id,
                            source: workspace.name.clone(),
                            pr_number: settlement.pr_number,
                        }),
                );
            Ok(())
        },
    );

    // [ORB-25966] Merge and settle the delivered pull requests whose
    // authorised delivery ended with nobody left to finish them. Runs after
    // settlement so a merge made elsewhere settles first. Owner entries only.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped_workspaces,
        Some("sweep.owner_auto_landing_failed"),
        (&mut *timer, SweepStep::AutoLanding),
        |workspace, runtime| {
            for landed in task::land_completion_authorized_tasks(runtime)? {
                tracing::info!(
                    target: "orbit_core::application::routines::sweep",
                    workspace = %workspace.name,
                    task_id = %landed.task_id,
                    pull_request = landed.pull_request,
                    "sweep.owner_auto_landed"
                );
            }
            Ok(())
        },
    );

    // A task settled by this pass can invalidate an act before the next read.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped_workspaces,
        Some("sweep.act_withdrawal_failed"),
        (&mut *timer, SweepStep::ActWithdrawal),
        |_, runtime| task::withdraw_finished_task_acts(runtime, deadline),
    );

    // Runs after settlement and landing, so a pull request that just landed
    // loses its label and cached waiting state in the same pass. Owner entries
    // only. Refreshes the cached waiting state even when no label is set,
    // sending no label request in that case.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped_workspaces,
        Some("sweep.approval_labels_failed"),
        (&mut *timer, SweepStep::ApprovalLabels),
        |_, runtime| task::refresh_awaiting_approval(runtime, now_utc),
    );

    // Fleet notices linked to a done task in another workspace this host
    // owns are materialized closed here; reads already report them closed,
    // so this only keeps the store honest. Like settlement it starts no
    // work, so it also runs before the host-shutdown hold. Owner entries
    // only.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped_workspaces,
        Some("sweep.notice_closure_failed"),
        (&mut *timer, SweepStep::NoticeClosure),
        |_, runtime| {
            if !runtime.base().role().is_replica() {
                run_notice_closure_tick(runtime)?;
            }
            Ok(())
        },
    );

    // Resident mandates whose deadline has passed end here, on the owner,
    // whether or not their cycle routine runs: expiry starts no work, so
    // like notice closure it runs before the host-shutdown hold. Owner
    // entries only; the expiry itself also refuses a replica runtime.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped_workspaces,
        Some("sweep.resident_deadline_expiry_failed"),
        (&mut *timer, SweepStep::MandateExpiry),
        |workspace, runtime| {
            let expired = resident::expire_resident_mandates_past_deadline(runtime, now_utc)?;
            if !expired.is_empty() {
                tracing::info!(
                    target: "orbit.core.sweep",
                    workspace = %workspace.name,
                    expired = ?expired,
                    "sweep.resident_deadline_expired"
                );
            }
            Ok(())
        },
    );
    report
}

/// Maintenance that follows scheduling: run resumption and wake, blocked
/// recovery and review evidence, forecasts and baseline holds. Reads the same
/// clock, deadline and scope; returns the accumulated skipped-workspace set.
pub(super) fn run_post_scheduling_maintenance(
    global_root: &Path,
    scope: TickScope,
    discovered: &DiscoveredWorkspaces,
    mut skipped_workspaces: BTreeSet<String>,
    timer: &mut PassTimer,
) -> BTreeSet<String> {
    let TickScope {
        deadline,
        now_utc,
        dry_run,
    } = scope;
    if dry_run {
        return skipped_workspaces;
    }
    let skipped = &mut skipped_workspaces;

    // [ORB-14273] After the executable generation settles, the clock resumes each
    // run the current upgrade interrupted at most once, and audits every run it
    // skips (an earlier upgrade's, an elapsed or stopped drain, a superseded one).
    if orbit_common::fs::generation::pending_switch(global_root).is_none() {
        workspaces::each_workspace_in_tick(
            discovered.entries.iter(),
            deadline,
            skipped,
            Some("sweep.upgrade_interrupted_runs_resume_failed"),
            (&mut *timer, SweepStep::UpgradeResume),
            |workspace, runtime| {
                let resumed = auto_resume_upgrade_interrupted_runs(runtime, now_utc)?;
                if !resumed.is_empty() {
                    tracing::info!(
                        target: "orbit.core.sweep",
                        workspace = %workspace.name,
                        resumed = resumed.len(),
                        "sweep.upgrade_interrupted_runs_resumed"
                    );
                }
                Ok(())
            },
        );
    }

    // [ORB-25991] Standing drain keeper: once the generation has settled and
    // after upgrade resume has had its turn, an owner whose
    // `workflow.standing_drain.enabled` is set and whose drain intent is `on`
    // gets one bounded drain when none is live and work waits. Off (the
    // default) reads and writes nothing. Owner entries only; replicas never
    // submit.
    if orbit_common::fs::generation::pending_switch(global_root).is_none() {
        workspaces::each_workspace_in_tick(
            discovered.entries.iter(),
            deadline,
            skipped,
            Some("sweep.standing_drain_keeper_failed"),
            (&mut *timer, SweepStep::DrainKeeper),
            |workspace, runtime| {
                if let Some(KeeperDecision::Submitted { run_id }) =
                    run_standing_drain_keeper_tick(runtime, now_utc)?
                {
                    tracing::info!(
                        target: "orbit.core.sweep",
                        workspace = %workspace.name,
                        run_id = %run_id,
                        "sweep.standing_drain_keeper_submitted"
                    );
                }
                Ok(())
            },
        );

        // Standing resident shift keeper: modelled on the standing-drain
        // keeper. Off until `resident.keeper.enabled` is set; opens a seat's
        // next shift on the owner at or after its staggered local start time.
        workspaces::each_workspace_in_tick(
            discovered.entries.iter(),
            deadline,
            skipped,
            Some("sweep.resident_shift_keeper_failed"),
            (&mut *timer, SweepStep::ResidentKeeper),
            |workspace, runtime| {
                match resident::ResidentSeats(runtime).run_keeper_tick(now_utc)? {
                    Some(resident::ResidentKeeperDecision::Opened {
                        seat,
                        task_id,
                        rights,
                    }) => {
                        tracing::info!(
                            target: "orbit.core.sweep",
                            workspace = %workspace.name,
                            seat = %seat,
                            task_id = %task_id,
                            rights = rights.len(),
                            "sweep.resident_shift_keeper_opened"
                        );
                    }
                    Some(resident::ResidentKeeperDecision::Failed { seat, error }) => {
                        tracing::warn!(
                            target: "orbit.core.sweep",
                            workspace = %workspace.name,
                            seat = %seat,
                            error = %error,
                            "sweep.resident_shift_keeper_fill_failed"
                        );
                    }
                    Some(resident::ResidentKeeperDecision::Skipped { .. }) | None => {}
                }
                Ok(())
            },
        );
    }

    // [ORB-14617] A delivery run held because the forge refused its push is
    // resumed from its checkpoints each tick, within its retry window; past
    // the window its tasks are blocked for a human.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped,
        Some("sweep.forge_held_runs_failed"),
        (&mut *timer, SweepStep::ForgeHeldRuns),
        |workspace, runtime| {
            let tick = auto_resume_forge_held_runs(runtime, now_utc)?;
            if !tick.resumed.is_empty() || !tick.expired.is_empty() {
                tracing::info!(
                    target: "orbit.core.sweep",
                    workspace = %workspace.name,
                    resumed = tick.resumed.len(),
                    expired = tick.expired.len(),
                    "sweep.forge_held_runs"
                );
            }
            Ok(())
        },
    );

    // [ORB-20158] A job run parked on an auto-task step is revisited when
    // due: the same logical run continues, it is never submitted again.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped,
        Some("sweep.parked_runs_wake_failed"),
        (&mut *timer, SweepStep::ParkedRuns),
        |workspace, runtime| {
            let woken = wake_parked_job_runs(runtime, now_utc)?;
            if !woken.is_empty() {
                tracing::info!(
                    target: "orbit.core.sweep",
                    workspace = %workspace.name,
                    woken = woken.len(),
                    "sweep.parked_runs_woken"
                );
            }
            Ok(())
        },
    );

    // The final-recovery backstop runs last: it only submits runs for tasks
    // already blocked, and stands down itself off the owner or with an empty
    // `workflow.purpose_crews.final_recovery` pool. Recovery must be followed
    // by evidence fulfilment per workspace; both steps recheck the same tick
    // deadline independently.
    for (workspace, runtime) in &discovered.entries {
        if !workspaces::tick_allows_workspace(deadline, workspace, skipped) {
            continue;
        }
        let recovery = timer.time(SweepStep::BlockedRecovery, Some(&workspace.name), || {
            task::run_blocked_task_recovery_tick(runtime, now_utc)
        });
        match recovery {
            Ok(tick) => {
                if !tick.dispatched.is_empty()
                    || !tick.settled.is_empty()
                    || !tick.rechecked.is_empty()
                {
                    tracing::info!(
                        target: "orbit.core.sweep",
                        workspace = %workspace.name,
                        dispatched = tick.dispatched.len(),
                        settled = tick.settled.len(),
                        rechecked = tick.rechecked.len(),
                        "sweep.blocked_task_recovery"
                    );
                }
            }
            Err(error) => tracing::warn!(
                target: "orbit.core.sweep",
                workspace = %workspace.name,
                error = %error,
                "sweep.blocked_task_recovery_failed"
            ),
        }
        // A held review whose only missing evidence is a Linux CodeQL
        // run gets that run here, on a Linux owner; one at a time.
        if !workspaces::tick_allows_workspace(deadline, workspace, skipped) {
            continue;
        }
        let fulfilment = timer.time(SweepStep::ReviewEvidence, Some(&workspace.name), || {
            run_review_evidence_fulfilment_tick(runtime, now_utc)
        });
        match fulfilment {
            Ok(tick) => {
                if !tick.dispatched.is_empty() {
                    tracing::info!(
                        target: "orbit.core.sweep",
                        workspace = %workspace.name,
                        dispatched = tick.dispatched.len(),
                        "sweep.review_evidence_fulfilment"
                    );
                }
            }
            Err(error) => tracing::warn!(
                target: "orbit.core.sweep",
                workspace = %workspace.name,
                error = %error,
                "sweep.review_evidence_fulfilment_failed"
            ),
        }
    }

    // Persist unattended forecasts on the owner clock as well as canonical
    // reads. The pass computes none: a forecast is heavy, so it only submits a
    // detached run for one due workspace, and none while one is live on the
    // host. Failures stay local to their workspace and never fail the tick.
    let mut forecast_submitted = false;
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped,
        Some("sweep.backlog_forecast_failed"),
        (&mut *timer, SweepStep::BacklogForecast),
        |workspace, runtime| {
            if !forecast_submitted
                && let Some(run_id) = submit_due_backlog_forecast(runtime, now_utc)?
            {
                forecast_submitted = true;
                tracing::info!(
                    target: "orbit.core.sweep",
                    workspace = %workspace.name,
                    run_id = %run_id,
                    "sweep.backlog_forecast_submitted"
                );
            }
            Ok(())
        },
    );

    // [ORB-14739, ORB-14823] Standing baseline-red holds are re-checked
    // here, never on a read or admission path. The tick reads only recorded
    // base results: a base tip nobody has checked gets one detached refresh
    // run per workspace, so the required command never runs under the sweep
    // lock. Admission reads the recorded verdict.
    workspaces::each_workspace_in_tick(
        discovered.entries.iter(),
        deadline,
        skipped,
        Some("sweep.baseline_holds_failed"),
        (&mut *timer, SweepStep::BaselineHolds),
        |workspace, runtime| {
            let refresh = task::run_baseline_hold_tick(runtime, deadline)?;
            if !refresh.lifted.is_empty()
                || !refresh.held.is_empty()
                || refresh.dispatched.is_some()
                || !refresh.repairs_filed.is_empty()
                || !refresh.repairs_linked.is_empty()
            {
                tracing::info!(
                    target: "orbit.core.sweep",
                    workspace = %workspace.name,
                    lifted = refresh.lifted.len(),
                    held = refresh.held.len(),
                    unchecked = refresh.unchecked.len(),
                    dispatched = refresh.dispatched.as_deref().unwrap_or_default(),
                    repairs_filed = refresh.repairs_filed.len(),
                    repairs_linked = refresh.repairs_linked.len(),
                    "sweep.baseline_holds"
                );
            }
            Ok(())
        },
    );
    skipped_workspaces
}
