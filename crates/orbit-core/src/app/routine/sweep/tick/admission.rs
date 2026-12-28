//! Work admission: owner landings, due routines, then auto-task schedulers.

use orbit_automation::routines::sweep::{PassTimer, SweepStep, run_sweep_core_timed};
use orbit_common::OrbitError;
use orbit_store::Store;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

use super::TickScope;
use crate::app::auto_task::SchedulerOptions;
use crate::app::auto_task::run_auto_task_scheduler_with_cache;
use crate::app::automation::SourceCache;
use crate::app::routine::loader::{DiscoveredWorkspaces, HostRoutines};
use crate::app::routine::sweep::dispatch::RuntimeDispatch;
use crate::app::routine::sweep::{
    AutoTaskSweepReport, RoutineSweepReport, SweepOptions, workspaces,
};
use crate::unit::landing;

/// What work admission reports back to the pass.
pub(super) struct WorkAdmissionReport {
    pub(super) reports: Vec<RoutineSweepReport>,
    pub(super) auto_task_reports: Vec<AutoTaskSweepReport>,
}

/// Dispatch owner landings, then the due routines, then the auto-task
/// schedulers, in that order. Reads the loaded workspaces, the deadline and
/// dry-run mode; returns the routine and auto-task rows.
pub(super) fn run_work_admission(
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
