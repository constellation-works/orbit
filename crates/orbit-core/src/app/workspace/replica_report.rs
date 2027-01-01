//! The replica readiness report behind `orbit workspace readiness` and
//! `GET /api/workspaces/<id>/replica-readiness` [ORB-30350]: one row for each
//! thing that must hold before this replica can pull work.
//!
//! Every row is read from a check Orbit already has: the registry, doctor's
//! `hosts`, `forge-remote`, `provider-auth`, `clock-unit` and `pull-*` probes,
//! the owner preflight `orbit run auto --pull` runs, and the replica workspace's
//! pull-drain record, process identity and stored state. It maps each check onto `pass`,
//! `warn`, `fail` or `skipped` and keeps its message and fix.

use orbit_common::process::identity::{
    ProbeOutcome, ProcessLiveness, is_stable_token, probe_process_liveness,
    probe_process_start_identity_for_token, stable_tokens_match,
};
use orbit_common::{Env, OrbitError};
use orbit_runtime::{is_explicit_data_dir, unregistered_workspace_error};
use orbit_store::maintenance::task_registry::{
    TaskRegistryStore, read_workspace_config_optional, task_registry_path,
};
use orbit_types::workflow::JobRunState;
use orbit_types::workspace::WorkspaceCheckoutRole;
use serde::Serialize;
use std::time::{Duration, Instant};

use crate::Core;
use crate::app::doctor::{
    Host, WorkspaceDoctorResult, WorkspaceDoctorStatus, doctor_report_probes,
};
use crate::app::run::PULL_DRAIN_JOB;
use crate::unit::distributed::resolve_pull_destination;

/// The report's rows, in order.
pub const READINESS_ROWS: [&str; 8] = [
    "registered",
    "owner-host",
    "owner-probe",
    "forge",
    "providers",
    "clock",
    "pull",
    "drain",
];

/// Doctor's check behind the `owner-host` row.
const HOSTS_CHECK: &str = "hosts";

/// One budget for the entire owner preflight, leaving room for the other
/// readiness checks before Fleet's 30-second request deadline.
const OWNER_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs doctor's probe named by its argument, or `None` when this build has
/// no probe of that name.
type DoctorProbe<'a> = dyn Fn(&str) -> Option<Vec<WorkspaceDoctorResult>> + Sync + 'a;

/// The report verifies the worker identity without reconciling durable runs.
enum PullWindow {
    Live(String, bool),
    Unknown,
    None,
}

/// One row's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadinessState {
    /// The check passed.
    Pass,
    /// The check found something that may stop pulling.
    Warn,
    /// The check found something that stops pulling.
    Fail,
    /// The check had nothing to judge yet.
    Skipped,
}

impl ReadinessState {
    /// A doctor row's state on this report's scale: an informational row
    /// reports no problem, so it passes.
    fn of_doctor(status: WorkspaceDoctorStatus) -> Self {
        match status {
            WorkspaceDoctorStatus::Ok | WorkspaceDoctorStatus::Info => Self::Pass,
            WorkspaceDoctorStatus::Warning => Self::Warn,
            WorkspaceDoctorStatus::Error => Self::Fail,
            WorkspaceDoctorStatus::Skipped => Self::Skipped,
        }
    }

    /// The wire token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Skipped => "skipped",
        }
    }

    /// Precedence when one row reads several checks: a failure, then a
    /// warning, then a check with nothing to judge, then a pass.
    fn rank(self) -> u8 {
        match self {
            Self::Fail => 3,
            Self::Warn => 2,
            Self::Skipped => 1,
            Self::Pass => 0,
        }
    }
}

/// One row of the report.
#[derive(Debug, Clone, Serialize)]
pub struct ReadinessRow {
    /// The row's name, one of [`READINESS_ROWS`].
    pub name: &'static str,
    /// The state of the check it reads, or the worst of several.
    pub state: ReadinessState,
    /// The check's own message.
    pub message: String,
    /// The exact command that fixes it, when the check names one.
    pub fix: Option<String>,
    /// The checks the row was read from.
    pub checks: Vec<String>,
}

/// The replica readiness report.
#[derive(Debug, Clone, Serialize)]
pub struct ReplicaReadiness {
    /// The workspace's id.
    pub workspace_id: String,
    /// The owner machine this replica pulls from.
    pub owner_machine_id: Option<String>,
    /// The selector `orbit run auto --pull` takes for that owner.
    pub pull_selector: Option<String>,
    /// One row per entry of [`READINESS_ROWS`], in that order.
    pub rows: Vec<ReadinessRow>,
}

/// Compose the report for the checkout `core` is bound to. A checkout that
/// is not a registered replica is refused with its role.
pub(super) fn report(
    core: &Core,
    env: &Env,
    host: &dyn Host,
) -> Result<ReplicaReadiness, OrbitError> {
    refuse_fresh_uninitialized_checkout(core)?;
    let Some((workspace, checkout)) = super::registry::bound_registration(core)? else {
        return Err(OrbitError::NotReplicaCheckout {
            role: "unregistered".to_string(),
        });
    };
    if let Some(refusal) = refuse_non_replica(checkout.role) {
        return Err(refusal);
    }
    let runtime = core.run()?;
    let workspace_id = runtime.base().workspace_runtime_binding().map_or_else(
        || workspace.id.clone(),
        |binding| binding.logical_workspace_id.clone(),
    );
    let owner = checkout
        .owner_machine_id
        .clone()
        .filter(|owner| !owner.trim().is_empty());
    let selector = owner
        .as_ref()
        .map(|owner| format!("{owner}/{workspace_id}"));
    let registered = registered_row(&workspace_id, owner.as_deref());

    // The host and owner probes reach other machines; run every check at once
    // so the report takes about as long as the slowest.
    let probe = |check: &str| {
        // `hosts` is judged for the selected owner alone: another owner's
        // skew does not stop this replica pulling.
        if let (HOSTS_CHECK, Some(owner)) = (check, owner.as_deref()) {
            return Some(vec![host.hosts_row(
                runtime.base().env(),
                &runtime.base().global_root(),
                Some(owner),
            )]);
        }
        doctor_report_probes()
            .find(|probe| probe.name == check)
            .map(|probe| probe.run(runtime, env, false, host))
    };
    let probe: &DoctorProbe<'_> = &probe;
    let rows = std::thread::scope(|scope| {
        let doctor = |name: &'static str, check: &'static str| {
            scope.spawn(move || doctor_row(name, &[check], probe))
        };
        let owner_host = scope.spawn(|| match owner {
            Some(_) => doctor_row("owner-host", &[HOSTS_CHECK], probe),
            None => ReadinessRow {
                name: "owner-host",
                state: ReadinessState::Skipped,
                message: "the registry names no owner to judge".to_string(),
                fix: None,
                checks: vec![HOSTS_CHECK.to_string()],
            },
        });
        let forge = doctor("forge", "forge-remote");
        let providers = scope.spawn(|| providers_row(probe));
        let clock = doctor("clock", "clock-unit");
        let pull = scope.spawn(|| {
            doctor_row(
                "pull",
                &["pull-gates", "pull-protocol", "pull-settlements"],
                probe,
            )
        });
        let owner_probe = scope.spawn(|| {
            owner_probe_row(selector.as_deref(), |selector, deadline| {
                resolve_pull_destination(runtime, selector, Some(deadline)).map(|_| ())
            })
        });
        let drain = scope.spawn(|| {
            let read = || -> Result<PullWindow, OrbitError> {
                let runs = runtime
                    .stored()
                    .stores()
                    .jobs()
                    .list_pending_or_running_job_runs(PULL_DRAIN_JOB)?;
                let mut unknown = false;
                for run in runs
                    .into_iter()
                    .filter(|run| run.state == JobRunState::Running)
                {
                    let Some(pid) = run.pid else {
                        unknown = true;
                        continue;
                    };
                    let token = run.pid_start_time.as_deref();
                    match probe_process_liveness(pid, token) {
                        ProcessLiveness::Exited => continue,
                        ProcessLiveness::Unknown => {
                            unknown = true;
                            continue;
                        }
                        ProcessLiveness::Alive => {}
                    }
                    // The general liveness probe conservatively calls an unverifiable PID
                    // alive. A public live claim requires a matching process identity.
                    let verified = token.filter(|token| is_stable_token(token)).is_some_and(
                        |token| {
                            matches!(
                                probe_process_start_identity_for_token(pid, token),
                                ProbeOutcome::Token(current) if stable_tokens_match(token, &current)
                            )
                        },
                    );
                    if !verified {
                        unknown = true;
                        continue;
                    }
                    let state = runtime
                        .stored()
                        .stores()
                        .jobs()
                        .read_run_state(&run.run_id)?;
                    return Ok(PullWindow::Live(
                        run.run_id,
                        state.is_some_and(|state| state.pull_drain.drain_admissions_stop.is_some()),
                    ));
                }
                Ok(if unknown {
                    PullWindow::Unknown
                } else {
                    PullWindow::None
                })
            };
            drain_row(read())
        });
        [
            owner_host,
            owner_probe,
            forge,
            providers,
            clock,
            pull,
            drain,
        ]
        .map(|handle| {
            handle.join().unwrap_or_else(|_| ReadinessRow {
                name: "unknown",
                state: ReadinessState::Fail,
                message: "the check panicked".to_string(),
                fix: None,
                checks: Vec::new(),
            })
        })
    });
    Ok(ReplicaReadiness {
        workspace_id,
        owner_machine_id: owner,
        pull_selector: selector,
        rows: std::iter::once(registered).chain(rows).collect(),
    })
}

/// Refuse a fresh, uninitialized checkout before `bound_registration` (or CLI
/// command-row admission) opens the host stores, so the operator is pointed at
/// `orbit workspace init` instead of `orbit task list`.
///
/// Leaves registered checkouts, explicit data directories, deregistered
/// checkouts with retained state, lost registries with remaining partitions,
/// and hosts that already have a task registry on the normal write-free open.
pub fn refuse_fresh_uninitialized_checkout(core: &Core) -> Result<(), OrbitError> {
    let base = core.base();
    if base.workspace_runtime_binding().is_some() {
        return Ok(());
    }
    let global_root = base.global_root();
    let paths = base.paths();
    if is_explicit_data_dir(&global_root, &paths.orbit_dir) {
        return Ok(());
    }
    let registry_path = task_registry_path(&global_root);
    if !matches!(registry_path.try_exists(), Ok(false)) {
        return Ok(());
    }
    TaskRegistryStore::refuse_lost(&registry_path)?;
    if read_workspace_config_optional(&paths.orbit_dir)?.is_some() {
        return Ok(());
    }
    Err(unregistered_workspace_error(&paths.repo_root))
}

/// The refusal a checkout registered with `role` earns from the report, or
/// `None` for a replica. A surface that knows the role before it opens the
/// workspace refuses with it there, so a refusal opens nothing.
pub fn refuse_non_replica(role: Option<WorkspaceCheckoutRole>) -> Option<OrbitError> {
    let role = role.unwrap_or(WorkspaceCheckoutRole::Owner);
    (role != WorkspaceCheckoutRole::Replica).then(|| OrbitError::NotReplicaCheckout {
        role: role.as_str().to_string(),
    })
}

/// `registered`: the registry's checkout row names a replica, and its owner.
fn registered_row(workspace_id: &str, owner: Option<&str>) -> ReadinessRow {
    let (state, message) = match owner {
        Some(owner) => (
            ReadinessState::Pass,
            format!(
                "this checkout is registered as a replica of '{workspace_id}' owned by {owner}"
            ),
        ),
        None => (
            ReadinessState::Fail,
            format!(
                "this checkout is registered as a replica of '{workspace_id}' but names no owner"
            ),
        ),
    };
    ReadinessRow {
        name: "registered",
        state,
        message,
        fix: owner
            .is_none()
            .then(|| format!("orbit workspace role {workspace_id} replica --owner <machine-id>")),
        checks: vec!["registry".to_string()],
    }
}

/// `providers`: doctor's `provider-auth` rows. An empty result reports
/// `skipped` so unjudged provider auth is not presented as a pass.
fn providers_row(probe: &DoctorProbe<'_>) -> ReadinessRow {
    doctor_row_with_empty("providers", &["provider-auth"], probe, || {
        "`provider-auth` reported nothing: no provider account is excluded from a pull drain \
         (accounts are judged only once a drain has run)"
            .to_string()
    })
}

/// A row read from doctor's probes named `checks`, in that order. Several
/// rows take the worst state; an empty probe reports `skipped`.
fn doctor_row(name: &'static str, checks: &[&str], probe: &DoctorProbe<'_>) -> ReadinessRow {
    doctor_row_with_empty(name, checks, probe, || {
        format!("`{}` reported nothing", checks.join("`, `"))
    })
}

fn doctor_row_with_empty(
    name: &'static str,
    checks: &[&str],
    probe: &DoctorProbe<'_>,
    empty_message: impl FnOnce() -> String,
) -> ReadinessRow {
    let mut rows: Vec<WorkspaceDoctorResult> = Vec::new();
    for check in checks {
        match probe(check) {
            Some(found) => rows.extend(found),
            None => {
                return ReadinessRow {
                    name,
                    state: ReadinessState::Fail,
                    message: format!("this build has no doctor check '{check}'"),
                    fix: None,
                    checks: vec![(*check).to_string()],
                };
            }
        }
    }
    if rows.is_empty() {
        return ReadinessRow {
            name,
            state: ReadinessState::Skipped,
            message: empty_message(),
            fix: None,
            checks: checks.iter().map(|check| (*check).to_string()).collect(),
        };
    }
    let state = rows
        .iter()
        .map(|row| ReadinessState::of_doctor(row.status))
        .max_by_key(|state| state.rank())
        .unwrap_or(ReadinessState::Pass);
    let message = if rows.len() == 1 {
        rows[0].message.clone()
    } else {
        rows.iter()
            .map(|row| format!("{}: {}", row.check_name, row.message))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let fixes = rows
        .iter()
        .filter(|row| ReadinessState::of_doctor(row.status) != ReadinessState::Pass)
        .filter_map(|row| row.remediation.clone())
        .collect::<Vec<_>>();
    ReadinessRow {
        name,
        state,
        message,
        fix: (!fixes.is_empty()).then(|| fixes.join(" ")),
        checks: rows.into_iter().map(|row| row.check_name).collect(),
    }
}

/// `owner-probe`: the owner preflight `orbit run auto --pull` runs before it
/// submits, with a shorter budget for this read.
fn owner_probe_row(
    selector: Option<&str>,
    preflight: impl FnOnce(&str, Instant) -> Result<(), OrbitError>,
) -> ReadinessRow {
    let deadline = Instant::now() + OWNER_PREFLIGHT_TIMEOUT;
    owner_probe_row_with_deadline(selector, deadline, preflight)
}

fn owner_probe_row_with_deadline(
    selector: Option<&str>,
    deadline: Instant,
    preflight: impl FnOnce(&str, Instant) -> Result<(), OrbitError>,
) -> ReadinessRow {
    let checks = vec!["orbit.drain.probe".to_string()];
    let Some(selector) = selector else {
        return ReadinessRow {
            name: "owner-probe",
            state: ReadinessState::Skipped,
            message: "the registry names no owner to probe".to_string(),
            fix: None,
            checks,
        };
    };
    match preflight(selector, deadline) {
        Ok(()) => ReadinessRow {
            name: "owner-probe",
            state: ReadinessState::Pass,
            message: format!("the owner admits this replica for `{selector}`"),
            fix: None,
            checks,
        },
        Err(_) if Instant::now() >= deadline => {
            let owner = selector
                .split_once('/')
                .map_or(selector, |(owner, _)| owner);
            ReadinessRow {
                name: "owner-probe",
                state: ReadinessState::Fail,
                message: format!(
                    "the owner preflight for `{selector}` timed out after {} seconds. Check the owner's SSH route and drain service, then retry readiness.",
                    OWNER_PREFLIGHT_TIMEOUT.as_secs()
                ),
                fix: Some(format!("orbit host show {owner}")),
                checks,
            }
        }
        Err(error) => {
            // The selector is this replica's own, so an unknown one means
            // this host has no route to its owner.
            let fix = matches!(error, OrbitError::UnknownSelector(_))
                .then(|| "orbit host add <ssh-target>".to_string());
            ReadinessRow {
                name: "owner-probe",
                state: ReadinessState::Fail,
                message: error.to_string(),
                fix,
                checks,
            }
        }
    }
}

/// `drain` retains its public `fleet-drains` check label.
fn drain_row(read: Result<PullWindow, OrbitError>) -> ReadinessRow {
    let checks = vec!["fleet-drains".to_string()];
    match read {
        Ok(window) => match window {
            PullWindow::Live(run_id, stopped) => ReadinessRow {
                name: "drain",
                state: ReadinessState::Pass,
                message: if stopped {
                    format!("pull drain {run_id} is live with admissions stopped")
                } else {
                    format!("pull drain {run_id} is live")
                },
                fix: None,
                checks,
            },
            PullWindow::Unknown => ReadinessRow {
                name: "drain",
                state: ReadinessState::Warn,
                message: "pull window liveness cannot be verified".to_string(),
                fix: None,
                checks,
            },
            PullWindow::None => ReadinessRow {
                name: "drain",
                state: ReadinessState::Skipped,
                message: "no pull window is live".to_string(),
                fix: None,
                checks,
            },
        },
        Err(error) => ReadinessRow {
            name: "drain",
            state: ReadinessState::Warn,
            message: format!("cannot read this workspace's drains: {error}"),
            fix: None,
            checks,
        },
    }
}

#[cfg(test)]
pub(super) fn probe_providers_row(
    probe: &(dyn Fn(&str) -> Option<Vec<WorkspaceDoctorResult>> + Sync),
) -> ReadinessRow {
    providers_row(probe)
}

#[cfg(test)]
pub(super) fn probe_doctor_row(
    name: &'static str,
    checks: &[&str],
    probe: &(dyn Fn(&str) -> Option<Vec<WorkspaceDoctorResult>> + Sync),
) -> ReadinessRow {
    doctor_row(name, checks, probe)
}

#[cfg(test)]
pub(super) fn probe_owner_probe_row_with_deadline(
    selector: Option<&str>,
    deadline: Instant,
    preflight: impl FnOnce(&str, Instant) -> Result<(), OrbitError>,
) -> ReadinessRow {
    owner_probe_row_with_deadline(selector, deadline, preflight)
}
