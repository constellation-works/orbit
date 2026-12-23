use chrono::Utc;
use orbit_automation::routines::due::natural_slot_grace_for_cadence;
use orbit_automation::routines::pass_start::PassStartLog;
use orbit_automation::routines::sweep::{
    PassTimer, SweepStep, record_held_pass, run_sweep_core_timed,
};
use orbit_clock::TICK_DEADLINE;
use orbit_common::OrbitError;
use orbit_common::observability::log_rotation::{self, LogRotationConfig};
use orbit_store::Store;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use super::dispatch::RuntimeDispatch;
use super::provider_usage;
use super::{
    AutoTaskSweepReport, ExternalMergeSweepReport, RoutineSweepReport, SweepOptions, SweepOutcome,
    workspaces,
};
use crate::app::auto_task::SchedulerOptions;
use crate::app::auto_task::run_auto_task_scheduler_with_cache;
use crate::app::automation::SourceCache;
use crate::app::notice::run_notice_closure_tick;
use crate::app::resident;
use crate::app::review::run_review_evidence_fulfilment_tick;
use crate::app::routine::RoutineMachineIdentity;
use crate::app::routine::RoutineStore;
use crate::app::routine::loader::HostRoutines;
use crate::app::routine::loader::{
    DiscoveredWorkspaces, RoutineCollection, RoutineLoadError, RoutineWorkspaceProvider,
    apply_peer_name_collisions, collect_host_routines,
};
use crate::app::run::KeeperDecision;
use crate::app::run::auto_resume_forge_held_runs;
use crate::app::run::auto_resume_upgrade_interrupted_runs;
use crate::app::run::run_standing_drain_keeper_tick;
use crate::app::run::wake_parked_job_runs;
use crate::app::task;
use crate::runtime::host_signal::{HostSignalProbe, default_host_signal_probe};
use crate::unit::backlog_forecast::submit_due_backlog_forecast;
use crate::unit::landing;
use crate::unit::pull_drain;
use crate::unit::routine_sweep_lock::try_acquire_routine_sweep_lock;
use crate::unit::store_opener::StoreOpener;

/// What one sweep pass reads, and the clock and host probe it judges due work
/// against. Production builds it with [`SweepContext::production`]; a test
/// sets the instant or the probe it needs.
pub struct SweepContext<'a> {
    /// Entry snapshot for the scheduler store and clock child defaults.
    pub env: &'a orbit_common::Env,
    /// The global root. The sweep lock and the host's scheduler state live
    /// under it.
    pub global_root: &'a Path,
    /// Discovers this host's workspaces and hands back their runtimes.
    pub workspace_provider: &'a dyn RoutineWorkspaceProvider,
    /// Reports a pending host shutdown, which holds admission.
    pub host_signals: Arc<dyn HostSignalProbe>,
    /// The instant due work is judged at.
    pub now_utc: chrono::DateTime<Utc>,
}

impl<'a> SweepContext<'a> {
    /// The default context: this host's shutdown probe and the wall clock.
    #[must_use]
    pub fn production(
        env: &'a orbit_common::Env,
        global_root: &'a Path,
        workspace_provider: &'a dyn RoutineWorkspaceProvider,
    ) -> Self {
        Self {
            env,
            global_root,
            workspace_provider,
            host_signals: default_host_signal_probe(),
            now_utc: Utc::now(),
        }
    }
}

/// The clock, tick deadline and dry-run mode every phase of one pass reads.
#[derive(Clone, Copy)]
struct TickScope {
    deadline: Instant,
    now_utc: chrono::DateTime<Utc>,
    dry_run: bool,
}

/// What pre-admission maintenance reports back to the pass.
#[derive(Default)]
struct PreAdmissionReport {
    clock_env_loaded: Vec<String>,
    external_merge_settlements: Vec<ExternalMergeSweepReport>,
}

/// What work admission reports back to the pass.
struct WorkAdmissionReport {
    reports: Vec<RoutineSweepReport>,
    auto_task_reports: Vec<AutoTaskSweepReport>,
}

/// Run one sweep pass against the default global root with a caller-supplied
/// workspace provider, using the production context.
pub fn run_sweep(
    opener: StoreOpener,
    env: &orbit_common::Env,
    options: SweepOptions,
    local_machine: RoutineMachineIdentity,
    workspace_provider: &dyn RoutineWorkspaceProvider,
    timer: &mut PassTimer,
) -> Result<SweepOutcome, OrbitError> {
    let global_root = crate::runtime::resolve_global_root(env)?;
    // The OS clock invokes this every minute forever; on macOS launchd
    // redirects stdout/stderr into `logs/sweep.log`. Opportunistically roll +
    // prune it here (rename-based, best-effort) so an always-on host cannot
    // grow it without bound. No-op until the file exceeds the
    // configured per-file budget. `run_sweep_pass_timed` (the explicit-context
    // seam) is left untouched so tests never rotate real logs.
    timer.time(SweepStep::Setup, None, || {
        log_rotation::rotate_and_prune(
            &orbit_clock::sweep_log_path(&global_root),
            &LogRotationConfig::default(),
        );
    });
    run_sweep_pass_timed(
        opener,
        SweepContext::production(env, &global_root, workspace_provider),
        options,
        local_machine,
        timer,
    )
}

/// Run one sweep pass against the context's global root, clock and probes.
/// Provider calls occur only after the sweep lock is held.
pub fn run_sweep_pass(
    opener: StoreOpener,
    context: SweepContext<'_>,
    options: SweepOptions,
    local_machine: RoutineMachineIdentity,
) -> Result<SweepOutcome, OrbitError> {
    run_sweep_pass_timed(
        opener,
        context,
        options,
        local_machine,
        &mut PassTimer::start(),
    )
}

/// [`run_sweep_pass`], timed into the caller's `timer`, so a caller can still
/// report where a pass that failed spent its time.
pub fn run_sweep_pass_timed(
    opener: StoreOpener,
    context: SweepContext<'_>,
    options: SweepOptions,
    local_machine: RoutineMachineIdentity,
    timer: &mut PassTimer,
) -> Result<SweepOutcome, OrbitError> {
    let mut outcome =
        timer.count_lock_time(|timer| run_pass(opener, context, options, local_machine, timer))?;
    outcome.timing = Some(timer.timing(outcome.skipped_workspaces.len()));
    Ok(outcome)
}

/// Log that a pass started at `at`. The caller holds the sweep lock. Clock
/// settings that cannot be read fail the pass later; the default cadence
/// stands in here.
fn record_pass_start(
    global_root: &Path,
    options: SweepOptions,
    at: chrono::DateTime<Utc>,
) -> PassStartLog {
    let cadence = workspaces::configured_sweep_options(global_root, options)
        .unwrap_or(options)
        .sweep_cadence_seconds;
    // A cadence too large to double fails the pass where it is used; zero
    // grace only keeps starts apart.
    let grace = natural_slot_grace_for_cadence(cadence).unwrap_or_default();
    PassStartLog::record(&global_root.join("state"), at, grace)
}

/// Log a pass that failed before it could be run, such as on unreadable host
/// settings. A pass that holds the sweep lock records its own start.
pub fn record_failed_pass_start(
    global_root: &Path,
    at: chrono::DateTime<Utc>,
) -> Result<(), OrbitError> {
    if let Some(_lock) = try_acquire_routine_sweep_lock(&global_root.join("state"))? {
        let _ = record_pass_start(global_root, SweepOptions::default(), at);
    }
    Ok(())
}

fn run_pass(
    opener: StoreOpener,
    context: SweepContext<'_>,
    options: SweepOptions,
    local_machine: RoutineMachineIdentity,
    timer: &mut PassTimer,
) -> Result<SweepOutcome, OrbitError> {
    let SweepContext {
        env,
        global_root,
        workspace_provider,
        host_signals,
        now_utc,
    } = context;
    let deadline = options
        .deadline
        .unwrap_or_else(|| Instant::now() + TICK_DEADLINE);
    let options = SweepOptions {
        deadline: Some(deadline),
        ..options
    };
    // One pass per host at a time: overlapping invocations from a slow prior
    // pass must not double-fire. flock releases on process death, so a
    // crashed sweep never wedges the next one. `lock_busy` reports a recorded
    // holder or a refusal that persisted past the unclaimed-lock grace period;
    // pin cleanup also uses this lock, and a refusal need not identify a holder.
    let setup = timer.step(SweepStep::Setup, None);
    let lock = try_acquire_routine_sweep_lock(&global_root.join("state"))?;
    let Some(_lock) = lock else {
        return Ok(SweepOutcome {
            machine_name: local_machine.machine_name,
            machine_id: local_machine.machine_id,
            lock_busy: true,
            ..SweepOutcome::default()
        });
    };

    // Before anything below can fail, so a pass that does still counts as one
    // that started when a slot's reason is read. A dry run and a scoped pass
    // fire nothing on the host's behalf and are left out, as from the history.
    let pass_start_log = if options.dry_run || workspace_provider.is_scoped() {
        PassStartLog::load(&global_root.join("state"))
    } else {
        record_pass_start(global_root, options, now_utc)
    };

    let store = RoutineStore {
        env,
        opener,
        global_root,
    }
    .open()?;
    // The OS unit and due calculation share this host-local setting. A
    // configured five-minute clock therefore keeps a slot natural for two
    // five-minute intervals instead of retaining the old 120-second default.
    let options = workspaces::configured_sweep_options(global_root, options)?;
    drop(setup);
    let scope = TickScope {
        deadline,
        now_utc,
        dry_run: options.dry_run,
    };
    // One runtime per active workspace; discovery and dispatch share them.
    let mut discovered = timer.time(SweepStep::Discovery, None, || {
        workspace_provider.discover_workspaces_until(global_root, deadline)
    })?;
    let mut skipped_workspaces: BTreeSet<String> =
        discovered.skipped_workspaces.iter().cloned().collect();
    let mut load_errors: Vec<RoutineLoadError> = discovered.errors.clone();
    let no_workspace_loaded = workspaces::no_workspace_loaded_row(&discovered);

    // [ORB-14173] [ORB-16354] Replica checkouts contribute only their
    // host-local worktree GC and store GC routines; the rest are reported
    // as owner work below.
    let collecting = timer.step(SweepStep::RoutineCollection, None);
    let mut host = if Instant::now() < deadline {
        let mut host = collect_host_routines(&discovered);
        // [ORB-28162] A scoped pass sees one workspace, but host scheduler
        // state is keyed by routine name alone, so a name another registered
        // workspace also declares must fail closed here as it does in status.
        // A scan the deadline cut short cannot rule a collision out, so the
        // pass then evaluates nothing, as when the deadline had already passed.
        let peers_complete = apply_peer_name_collisions(
            workspace_provider,
            global_root,
            &discovered,
            &mut host,
            Some(deadline),
        )?;
        if peers_complete {
            host
        } else {
            skipped_workspaces.extend(
                discovered
                    .entries
                    .iter()
                    .chain(&discovered.replicas)
                    .map(|(workspace, _)| workspace.name.clone()),
            );
            HostRoutines {
                collection: RoutineCollection::default(),
                owner_only: Vec::new(),
            }
        }
    } else {
        skipped_workspaces.extend(
            discovered
                .entries
                .iter()
                .chain(&discovered.replicas)
                .map(|(workspace, _)| workspace.name.clone()),
        );
        HostRoutines {
            collection: RoutineCollection::default(),
            owner_only: Vec::new(),
        }
    };
    drop(collecting);
    load_errors.append(&mut host.collection.errors);
    // What a missed slot's reason is later read from.
    host.collection.unloaded_workspaces = discovered
        .errors
        .iter()
        .map(|error| error.source_workspace.clone())
        .chain(discovered.unloaded_workspaces.iter().cloned())
        .collect();
    host.collection.partial = workspace_provider.is_scoped();
    host.collection.pass_start_log = pass_start_log;

    let PreAdmissionReport {
        clock_env_loaded,
        external_merge_settlements,
    } = run_pre_admission_maintenance(
        env,
        global_root,
        scope,
        &mut discovered,
        &mut skipped_workspaces,
        &mut load_errors,
        timer,
    );

    // [ORB-12968] A host shutdown inside the hold horizon would kill anything
    // this tick starts, so the whole fire phase — routines and auto-tasks —
    // stands down for it. A later schedule does not. Cursors are not advanced
    // while held, so once the schedule is cancelled, the horizon lifts, or
    // the host is back, each routine's own `missed_run` policy decides what
    // the held slots become, exactly as after any other downtime. The fixed
    // horizon is judged against this tick's clock.
    if let Some(shutdown) = workspaces::shutdown_holding_admission(host_signals.as_ref(), now_utc) {
        let reason = shutdown.hold_reason();
        tracing::warn!(
            target: "orbit.core.sweep",
            mode = shutdown.mode.as_str(),
            scheduled_at = %shutdown.scheduled_at,
            routines = host.collection.routines.len(),
            "sweep.host_shutdown_hold: {}; no routine or auto-task fires this tick",
            shutdown.describe(),
        );
        record_held_pass(&store, &host.collection, options, now_utc)?;
        return Ok(SweepOutcome {
            machine_name: local_machine.machine_name,
            machine_id: local_machine.machine_id,
            lock_busy: false,
            reports: host
                .collection
                .routines
                .iter()
                .map(|routine| RoutineSweepReport {
                    routine: routine.definition.name.clone(),
                    source: routine.source_workspace.clone(),
                    origin: routine.origin.as_str(),
                    action: "skipped",
                    reason: Some(reason.clone()),
                    slot: None,
                    run_id: None,
                    batch: Vec::new(),
                    elapsed_ms: 0,
                })
                .collect(),
            auto_task_reports: Vec::new(),
            load_errors,
            clock_env_loaded,
            no_workspace_loaded,
            external_merge_settlements,
            deadline_exceeded: Instant::now() >= deadline,
            skipped_workspaces: skipped_workspaces.into_iter().collect(),
            timing: None,
        });
    }

    let WorkAdmissionReport {
        reports,
        auto_task_reports,
    } = run_work_admission(
        &store,
        &discovered,
        &host,
        options,
        scope,
        &mut skipped_workspaces,
        timer,
    )?;

    let skipped_workspaces =
        run_post_scheduling_maintenance(global_root, scope, &discovered, skipped_workspaces, timer);

    let deadline_exceeded = Instant::now() >= deadline;
    if deadline_exceeded {
        tracing::error!(target: "orbit.core.sweep", skipped_workspaces = ?skipped_workspaces,
            "sweep.tick_deadline: tick budget exhausted; remaining work waits for the next tick");
    }
    Ok(SweepOutcome {
        machine_name: local_machine.machine_name,
        machine_id: local_machine.machine_id,
        lock_busy: false,
        reports,
        auto_task_reports,
        load_errors,
        clock_env_loaded,
        no_workspace_loaded,
        external_merge_settlements,
        deadline_exceeded,
        skipped_workspaces: skipped_workspaces.into_iter().collect(),
        timing: None,
    })
}

/// Maintenance that starts no work, so it also runs during an admission hold.
/// Reads discovery, the tick deadline and dry-run mode; credential and
/// lease-lifetime sweeps happen here, and the external-merge settlements it
/// makes are returned for the outcome. Skips and load errors update in place.
fn run_pre_admission_maintenance(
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

/// Dispatch owner landings, then the due routines, then the auto-task
/// schedulers, in that order. Reads the loaded workspaces, the deadline and
/// dry-run mode; returns the routine and auto-task rows.
fn run_work_admission(
    store: &Store,
    discovered: &DiscoveredWorkspaces,
    host: &HostRoutines,
    options: SweepOptions,
    scope: TickScope,
    skipped_workspaces: &mut BTreeSet<String>,
    timer: &mut PassTimer,
) -> Result<WorkAdmissionReport, OrbitError> {
    let TickScope {
        deadline,
        now_utc,
        dry_run,
    } = scope;

    // Only owners resume authorized landing work. Honor dry runs, the tick
    // deadline and shutdown admission above; replicas never dispatch landings.
    if !dry_run {
        for (workspace, runtime) in &discovered.entries {
            if Instant::now() >= deadline {
                skipped_workspaces.insert(workspace.name.clone());
                continue;
            }
            let dispatched = timer.time(SweepStep::LandingDispatch, Some(&workspace.name), || {
                landing::dispatch_landing_requests_at(runtime, now_utc)
            });
            if let Err(error) = dispatched {
                tracing::warn!(
                    target: "orbit_core::application::routines::sweep",
                    workspace = %workspace.name,
                    %error,
                    "sweep.owner_landing_dispatch_failed"
                );
            }
        }
    }

    let dispatch = RuntimeDispatch {
        runtimes: discovered
            .entries
            .iter()
            .chain(&discovered.replicas)
            .map(|(_, runtime)| (runtime.base().shared_root(), runtime))
            .collect(),
        shown_runs: RefCell::new(HashMap::new()),
        source_cache: SourceCache::default(),
    };

    let collection = &host.collection;
    let mut reports = run_sweep_core_timed(
        store, collection, &dispatch, options, now_utc, deadline, timer,
    )?;
    skipped_workspaces.extend(
        reports
            .iter()
            .filter(|report| report.reason.as_deref() == Some("tick_deadline"))
            .map(|report| report.source.clone()),
    );
    // A definition targeting a retired job is skipped, not broken: one
    // non-noteworthy row per pass, never a load error on every tick.
    reports.extend(collection.retired.iter().map(|routine| RoutineSweepReport {
        routine: routine.name.clone(),
        source: routine.source_workspace.clone(),
        origin: routine.origin.as_str(),
        action: "retired",
        reason: Some(routine.reason.clone()),
        slot: None,
        run_id: None,
        batch: Vec::new(),
        elapsed_ms: 0,
    }));
    reports.extend(host.owner_only.iter().map(|owned| RoutineSweepReport {
        routine: owned.routine.definition.name.clone(),
        source: owned.routine.source_workspace.clone(),
        origin: owned.routine.origin.as_str(),
        action: "skipped",
        reason: Some(format!("owner_only_in_replica: {}", owned.reason)),
        slot: None,
        run_id: None,
        batch: Vec::new(),
        elapsed_ms: 0,
    }));

    // Auto-tasks run second so their task-store writes cannot delay routine
    // dispatch. Only owner checkouts mint: a replica holds no task store of
    // its own. The phase is bounded by this pass's discovered workspaces and
    // each scheduler's finite definition collection. A workspace-level error
    // becomes one row and never prevents the remaining workspaces from running.
    let mut auto_task_reports = Vec::new();
    for (workspace, runtime) in &discovered.entries {
        if !workspaces::tick_allows_workspace(deadline, workspace, skipped_workspaces) {
            auto_task_reports.push(AutoTaskSweepReport {
                name: "auto-tasks".into(),
                source: workspace.name.clone(),
                action: "skipped",
                reason: Some("tick_deadline".into()),
                slot: None,
                task_id: None,
            });
            continue;
        }
        let scheduled = timer.time(SweepStep::AutoTasks, Some(&workspace.name), || {
            run_auto_task_scheduler_with_cache(
                runtime,
                now_utc,
                SchedulerOptions { dry_run },
                &dispatch.source_cache,
            )
        });
        let rows = match scheduled {
            Ok(outcome) => {
                let mut rows: Vec<AutoTaskSweepReport> = outcome
                    .reports
                    .into_iter()
                    .map(|report| AutoTaskSweepReport {
                        name: report.name,
                        source: workspace.name.clone(),
                        action: if report.action == "fired" {
                            "minted"
                        } else {
                            report.action
                        },
                        reason: report.reason,
                        slot: report.slot,
                        task_id: report.task_id,
                    })
                    .collect();
                rows.extend(outcome.errors.into_iter().map(|error| {
                    AutoTaskSweepReport {
                        name: error
                            .path
                            .as_ref()
                            .and_then(|path| path.file_stem())
                            .and_then(|name| name.to_str())
                            .unwrap_or("auto-task")
                            .to_string(),
                        source: workspace.name.clone(),
                        action: "error",
                        reason: Some(error.message),
                        slot: None,
                        task_id: None,
                    }
                }));
                rows
            }
            Err(error) => vec![AutoTaskSweepReport {
                name: "auto-tasks".to_string(),
                source: workspace.name.clone(),
                action: "error",
                reason: Some(error.to_string()),
                slot: None,
                task_id: None,
            }],
        };
        auto_task_reports.extend(rows);
    }
    Ok(WorkAdmissionReport {
        reports,
        auto_task_reports,
    })
}

/// Maintenance that follows scheduling: run resumption and wake, blocked
/// recovery and review evidence, forecasts and baseline holds. Reads the same
/// clock, deadline and scope; returns the accumulated skipped-workspace set.
fn run_post_scheduling_maintenance(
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
