//! The pass itself: its entry points, the sweep lock and the order of phases.

use chrono::Utc;
use orbit_automation::routines::due::natural_slot_grace_for_cadence;
use orbit_automation::routines::pass_start::PassStartLog;
use orbit_automation::routines::sweep::{PassTimer, SweepStep, record_held_pass};
use orbit_clock::TICK_DEADLINE;
use orbit_common::OrbitError;
use orbit_common::observability::log_rotation::{self, LogRotationConfig};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Instant;

use super::admission::{WorkAdmissionReport, run_work_admission};
use super::maintenance::{
    PreAdmissionReport, run_post_scheduling_maintenance, run_pre_admission_maintenance,
};
use super::{SweepContext, TickScope};
use crate::app::routine::RoutineMachineIdentity;
use crate::app::routine::RoutineStore;
use crate::app::routine::loader::HostRoutines;
use crate::app::routine::loader::{
    RoutineCollection, RoutineLoadError, RoutineWorkspaceProvider, apply_peer_name_collisions,
    collect_host_routines,
};
use crate::app::routine::sweep::{RoutineSweepReport, SweepOptions, SweepOutcome, workspaces};
use crate::unit::routine_sweep_lock::try_acquire_routine_sweep_lock;
use crate::unit::store_opener::StoreOpener;

/// Run one sweep pass against the default global root with a caller-supplied
/// workspace provider, using the production context.
pub fn run_sweep(
    opener: StoreOpener,
    env: &orbit_common::EnvSnapshot,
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
