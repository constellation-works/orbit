//! The complete `orbit doctor` report: the workspace checks, then the host,
//! provider and client checks around them.
//!
//! The CLI and the dashboard's Doctor panel both run [`doctor_report_probes`],
//! so the two surfaces report the same checks with the same fields. Every
//! probe here is read-only; repairs stay separate functions
//! that only the `orbit doctor` repair flags run.

use orbit_common::Env;
use orbit_config::{ConfigRoots, ResolvedConfig, canonical_crew_pool};
use orbit_types::task::{HostOs, quoted_labels};
use orbit_types::workflow::{ExecutorDef, provider_account_label};
use serde_json::{Value, json};

use super::WorkspaceConvergencePort;
use super::browser_kit::browser_kit_rows;
use super::command::Probe;
use super::git_protection::git_protection_row;
use super::permission::state_directory_permissions_row;
use super::scan_worker::{forced_pool_size, spawn_scan_worker};
use super::script_grant::script_grant_rows;
use super::standing_drain::standing_drain_row;
use super::worker_containment::worker_containment_row;
use super::{DoctorProbe, Host, WORKSPACE_PROBES, WorkspaceDoctorResult, WorkspaceDoctorStatus};
use crate::app::port::DoctorWorkspaceConvergence;
use crate::app::routine::ClockUnitInspection;
use crate::app::routine::ClockUnitVerdict;
use crate::app::routine::inspect_clock_unit;
use crate::app::run::build_budget_capacity_warnings;
use crate::app::task;
use crate::runtime::Base;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::distributed::active_pull_auth_exclusions;

/// The checks after the workspace ones, in report order.
const REPORT_PROBES: &[DoctorProbe] = &[
    DoctorProbe::many("build-budget", |probe| {
        build_budget_rows(probe.runtime.host())
    }),
    DoctorProbe::one("state-directory-permissions", |probe| {
        state_directory_permissions_row(probe.runtime)
    })
    .slow(),
    DoctorProbe::one("git-protection", |probe| {
        git_protection_row(probe.runtime.base())
    })
    .slow(),
    DoctorProbe::one("worker-containment", |probe| {
        worker_containment_row(probe.runtime.base())
    }),
    DoctorProbe::many("script-grants", |probe| {
        script_grant_rows(probe.runtime.stored())
    }),
    DoctorProbe::many("provider", |probe| {
        routed_provider_rows(probe.runtime.stored(), probe.env)
    }),
    DoctorProbe::many("provider-auth", |probe| provider_auth_rows(probe.runtime)),
    DoctorProbe::one("github-auth", |probe| {
        super::github_auth::github_auth_row(
            &probe.runtime.base().paths().repo_root,
            probe.runtime.base().env(),
            probe.operator_run,
        )
    })
    .slow(),
    DoctorProbe::many("provider-limits", |probe| {
        provider_limit_rows(probe.runtime.host())
    }),
    DoctorProbe::one("mcp-registration", |probe| {
        mcp_registration_row(
            probe,
            orbit_common::fs::path::home_dir(probe.env).ok().as_deref(),
        )
    }),
    // Machine-global checks: they read the operator's home, not the workspace.
    DoctorProbe::one("clock-unit", |probe| {
        clock_unit_row(&probe.runtime.base().global_root())
    }),
    DoctorProbe::one("hosts", |probe| {
        probe.host.hosts_row(
            probe.runtime.base().env(),
            &probe.runtime.base().global_root(),
            None,
        )
    }),
    DoctorProbe::many("browser-kit", browser_kit_rows).slow(),
    DoctorProbe::one("workspace-convergence", |probe| {
        DoctorWorkspaceConvergence(probe.runtime.base()).host_workspace_convergence_row()
    }),
    DoctorProbe::one("build", |_| build_row()),
    DoctorProbe::one("host-labels", |probe| host_labels_row(probe.runtime.base())),
    DoctorProbe::one("standing-drain", |probe| {
        standing_drain_row(probe.runtime.host())
    })
    .slow(),
    DoctorProbe::one("plugin-enablement", |probe| {
        plugin_enablement_row(probe.runtime.base())
    }),
];

/// Most probes `run_doctor_report` runs at once.
const MAX_PARALLEL_PROBES: usize = 8;

/// A `[plugin_enablement]` table in the global (host) config: refused at
/// load, so every owner-served call fails until it is removed. Reported
/// here directly from the file; when the table keeps the runtime from opening
/// at all, [`misplaced_plugin_enablement_row`] gives the row without one.
fn plugin_enablement_row(runtime: &Base) -> WorkspaceDoctorResult {
    plugin_enablement_row_for(&runtime.global_root())
}

/// The `plugin-enablement` row for the host config under `global_root`, only
/// when it holds the misplaced table.
///
/// `orbit doctor` calls this before any runtime exists: the table makes the
/// layered config refuse to load, so the runtime the report probes need never
/// opens. A clean, absent or unreadable host config yields `None`, leaving the
/// caller's own error to stand.
pub fn misplaced_plugin_enablement_row(
    global_root: &std::path::Path,
) -> Option<WorkspaceDoctorResult> {
    let row = plugin_enablement_row_for(global_root);
    (row.status == WorkspaceDoctorStatus::Error).then_some(row)
}

/// The `plugin-enablement` row for the host config under `global_root`.
pub(super) fn plugin_enablement_row_for(global_root: &std::path::Path) -> WorkspaceDoctorResult {
    let path = global_root.join("config.toml");
    match orbit_config::misplaced_global_plugin_enablement(&path) {
        Ok(Some(misplaced)) => WorkspaceDoctorResult {
            check_name: "plugin-enablement".into(),
            status: WorkspaceDoctorStatus::Error,
            message: format!(
                "[plugin_enablement] is misplaced in host config '{}' on host '{}': it is a workspace setting and its presence fails every config load on this host",
                misplaced.path.display(),
                misplaced.host
            ),
            remediation: Some(orbit_config::global_plugin_enablement_fix(&misplaced.path)),
            call: None,
            duration_ms: 0,
        },
        Ok(None) => WorkspaceDoctorResult {
            check_name: "plugin-enablement".into(),
            status: WorkspaceDoctorStatus::Ok,
            message: "no [plugin_enablement] table in the host config".into(),
            remediation: None,
            call: None,
            duration_ms: 0,
        },
        Err(error) => WorkspaceDoctorResult {
            check_name: "plugin-enablement".into(),
            status: WorkspaceDoctorStatus::Warning,
            message: format!("cannot inspect host config '{}': {error}", path.display()),
            remediation: Some(
                "Fix the host config file named above, then rerun `orbit doctor`.".into(),
            ),
            call: None,
            duration_ms: 0,
        },
    }
}

/// The commit this binary was built from, so a session can tell whether a
/// landed fix is live on the host. A dirty or commit-less build proves nothing
/// about ancestry, and the row says so.
fn build_row() -> WorkspaceDoctorResult {
    let build = orbit_common::process::build::current_orbit_build();
    let (message, remediation) = match (build.source_commit.as_deref(), build.dirty) {
        (Some(commit), false) => (
            format!("Orbit {} was built from commit {commit}.", build.version),
            None,
        ),
        (Some(commit), true) => (
            format!(
                "Orbit {} was built from commit {commit} with uncommitted changes, so the \
                 commit does not prove which fixes this binary holds.",
                build.version
            ),
            Some("Install a binary built from a clean checkout to read a reliable commit."),
        ),
        (None, _) => (
            format!(
                "Orbit {} does not know its commit: it was not built from a Git checkout, so \
                 no landed fix can be confirmed from it.",
                build.version
            ),
            Some("Install a binary built from a Git checkout to read its commit."),
        ),
    };
    WorkspaceDoctorResult {
        check_name: "build".into(),
        status: WorkspaceDoctorStatus::Info,
        message,
        remediation: remediation.map(str::to_string),
        call: None,
        duration_ms: 0,
    }
}

/// The capability labels this host carries for tasks' `requires_labels`:
/// its `machine.labels` plus its OS as an implicit label.
fn host_labels_row(runtime: &Base) -> WorkspaceDoctorResult {
    let labels = runtime.host_labels().into_iter().collect::<Vec<_>>();
    let message = if labels.is_empty() {
        "This host carries no capability labels: `machine.labels` is unset and its OS is \
         unknown."
            .to_string()
    } else {
        format!(
            "This host carries capability labels {} (`machine.labels` plus its OS).",
            quoted_labels(&labels)
        )
    };
    WorkspaceDoctorResult {
        check_name: "host-labels".into(),
        status: WorkspaceDoctorStatus::Info,
        message,
        remediation: runtime.machine_labels().is_empty().then(|| {
            "Declare `machine.labels` in machine settings for tasks that require a capability \
             this host has."
                .to_string()
        }),
        call: None,
        duration_ms: 0,
    }
}

fn build_budget_rows(runtime: &crate::runtime::Host) -> Vec<WorkspaceDoctorResult> {
    match build_budget_capacity_warnings(runtime) {
        Ok(warnings) if warnings.is_empty() => vec![WorkspaceDoctorResult {
            check_name: "build-budget".into(),
            status: WorkspaceDoctorStatus::Ok,
            message: "No running drain exceeds host build slots.".into(),
            remediation: None,
            call: None,
            duration_ms: 0,
        }],
        Ok(warnings) => warnings.into_iter().map(|warning| WorkspaceDoctorResult {
            check_name: "build-budget".into(),
            status: WorkspaceDoctorStatus::Warning,
            message: format!(
                "{}: {}",
                warning["run_id"].as_str().unwrap_or("drain"),
                warning["message"].as_str().unwrap_or("capacity mismatch")
            ),
            remediation: Some(format!(
                "Set ORBIT_BUILD_SLOTS or edit {}; or lower orbit run concurrency.",
                warning["settings_file"]
                    .as_str()
                    .unwrap_or("~/.orbit/cache/build-budget/slots")
            )),
            call: None,
            duration_ms: 0,
        }).collect(),
        Err(error) => vec![WorkspaceDoctorResult {
            check_name: "build-budget".into(),
            status: WorkspaceDoctorStatus::Warning,
            message: format!("Cannot inspect build-budget capacity: {error}"),
            remediation: Some(
                "Check ORBIT_BUILD_SLOTS and ~/.orbit/cache/build-budget/slots, then rerun orbit doctor."
                    .into(),
            ),
            call: None,
            duration_ms: 0,
        }],
    }
}

/// Every read-only check `orbit doctor` reports, in report order.
pub fn doctor_report_probes() -> impl Iterator<Item = &'static DoctorProbe> {
    WORKSPACE_PROBES.iter().chain(REPORT_PROBES)
}

/// Run every check in [`doctor_report_probes`] and return their rows in
/// report order. `deep` scans every database page with SQLite quick_check.
///
/// The probes are independent and read-only, so they run on a small pool of
/// scoped threads, the probes marked slow first: the report takes about as
/// long as its slowest probe rather than the sum of all of them. Each row
/// still carries its own probe's time.
pub fn run_doctor_report(
    runtime: &Run,
    env: &Env,
    deep: bool,
    host: &dyn Host,
) -> Vec<WorkspaceDoctorResult> {
    run_selected_probes(runtime, env, deep, host, false).0
}

pub(super) fn run_selected_probes(
    runtime: &Run,
    env: &Env,
    deep: bool,
    host: &dyn Host,
    quick: bool,
) -> (Vec<WorkspaceDoctorResult>, Vec<&'static str>) {
    let (deferred, probes): (Vec<&DoctorProbe>, Vec<&DoctorProbe>) =
        doctor_report_probes().partition(|probe| quick && probe.deep_only);
    let deferred = deferred.into_iter().map(|probe| probe.name).collect();
    // Report positions in dispatch order; a stable sort keeps table order
    // within the slow and the cheap probes.
    let mut dispatch = (0..probes.len()).collect::<Vec<_>>();
    dispatch.sort_by_key(|&index| !probes[index].is_slow());
    let workers = forced_pool_size(MAX_PARALLEL_PROBES, probes.len()).unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .clamp(1, MAX_PARALLEL_PROBES)
            .min(probes.len())
    });
    if workers <= 1 {
        let rows = probes
            .iter()
            .flat_map(|probe| probe.for_operator().run(runtime, env, deep, host))
            .collect();
        return (rows, deferred);
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut slots: Vec<Option<Vec<WorkspaceDoctorResult>>> = vec![None; probes.len()];
    let work = || {
        let mut done = Vec::new();
        loop {
            let turn = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(&index) = dispatch.get(turn) else {
                return done;
            };
            done.push((
                index,
                probes[index].for_operator().run(runtime, env, deep, host),
            ));
        }
    };
    let finished = std::thread::scope(|scope| {
        // The OS may refuse a thread. A worker that cannot start leaves its
        // probes to the others, and the calling thread works the same queue,
        // so every probe still runs, and reports in table order, with none.
        let workers = (1..workers)
            .filter_map(|_| spawn_scan_worker(scope, work).ok())
            .collect::<Vec<_>>();
        let mut finished = work();
        for worker in workers {
            finished.extend(
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
        }
        finished
    });
    for (index, rows) in finished {
        slots[index] = Some(rows);
    }
    (slots.into_iter().flatten().flatten().collect(), deferred)
}

/// One row as `orbit doctor --json` and the dashboard's `/api/doctor` emit it.
pub fn doctor_row_json(row: &WorkspaceDoctorResult) -> Value {
    let mut shown = json!({
        "check": row.check_name,
        "duration_ms": row.duration_ms,
        "status": match row.status {
            WorkspaceDoctorStatus::Ok => "ok",
            WorkspaceDoctorStatus::Warning => "warning",
            WorkspaceDoctorStatus::Error => "error",
            WorkspaceDoctorStatus::Skipped => "skipped",
            WorkspaceDoctorStatus::Info => "info",
        },
        "message": row.message,
        "remediation": row.remediation,
    });
    if let Some(call) = &row.call {
        shown["call"] = json!(call);
    }
    shown
}

/// Check only crews that normal workflow routing can select. A disabled crew
/// is never drawn, so a missing CLI or executor for it is not a readiness
/// failure; a disabled default or system lane is reported separately as a
/// config warning. Provider auth is deliberately not probed: a status command
/// may refresh credentials or call the network, while `doctor` must stay fast
/// and read-only.
fn routed_provider_rows(runtime: &Stored, env: &Env) -> Vec<WorkspaceDoctorResult> {
    let config = match ResolvedConfig::load(
        env,
        &ConfigRoots::new(runtime.base().global_root(), runtime.base().shared_root()),
    ) {
        Ok(config) => config,
        Err(error) => {
            return vec![WorkspaceDoctorResult {
                check_name: "provider-routing".to_string(),
                status: WorkspaceDoctorStatus::Error,
                message: format!("cannot inspect effective crew routing: {error}"),
                remediation: Some(
                    "Repair the config reported by `orbit doctor`, then rerun it.".to_string(),
                ),
                call: None,
                duration_ms: 0,
            }];
        }
    };

    let names = match routed_crew_names(&config) {
        Ok(names) => names,
        Err(message) => {
            return vec![WorkspaceDoctorResult {
                check_name: "provider-routing".to_string(),
                status: WorkspaceDoctorStatus::Error,
                message,
                remediation: Some(
                    "Repair the config reported by `orbit doctor`, then rerun it.".to_string(),
                ),
                call: None,
                duration_ms: 0,
            }];
        }
    };

    names.into_iter().map(|name| {
        let check_name = format!("provider:{name}");
        let Some(crew) = orbit_types::identity::find_crew(&name, &config.crews) else {
            return WorkspaceDoctorResult {
                check_name,
                status: WorkspaceDoctorStatus::Error,
                message: format!("routed crew '{name}' is not configured"),
                remediation: Some(format!("Define crew '{name}' in config.toml or change workflow routing.")),
                call: None,
                duration_ms: 0,
            };
        };
        let provider = &crew.assignment.provider;
        match runtime.get_executor_def(provider) {
            // Unsupported here, not missing: the rule `orbit doctor providers`
            // applies, so the operator is not told to install it on this host.
            Ok(Some(def)) if unsupported_on_this_os(&def) => WorkspaceDoctorResult {
                check_name,
                status: WorkspaceDoctorStatus::Skipped,
                message: format!("crew '{name}' uses provider '{provider}', which is unsupported on this OS"),
                remediation: None,
                call: None,
                duration_ms: 0,
            },
            Ok(Some(def)) => match def.command.as_deref() {
                Some(program) => match runtime.base().locate_provider_launcher(program) {
                    Some(path) => WorkspaceDoctorResult {
                        check_name,
                        status: WorkspaceDoctorStatus::Ok,
                        message: format!("crew '{name}' uses provider '{provider}'; CLI '{}' found at {} (authentication not checked)", program, path.display()),
                        remediation: None,
                        call: None,
                        duration_ms: 0,
                    },
                    None => WorkspaceDoctorResult {
                        check_name,
                        status: WorkspaceDoctorStatus::Error,
                        message: format!("crew '{name}' uses provider '{provider}'; CLI '{program}' was not found"),
                        remediation: Some(format!("Install the '{program}' CLI or change crew '{name}' to an available provider.")),
                        call: None,
                        duration_ms: 0,
                    },
                },
                None => WorkspaceDoctorResult {
                    check_name,
                    status: WorkspaceDoctorStatus::Skipped,
                    message: format!("crew '{name}' uses provider '{provider}', which has no CLI command"),
                    remediation: None,
                    call: None,
                    duration_ms: 0,
                },
            },
            Ok(None) => WorkspaceDoctorResult {
                check_name,
                status: WorkspaceDoctorStatus::Error,
                message: format!("crew '{name}' uses provider '{provider}', but no executor definition exists"),
                remediation: Some(format!("Restore the '{provider}' executor definition or change crew '{name}'.")),
                call: None,
                duration_ms: 0,
            },
            Err(error) => WorkspaceDoctorResult {
                check_name,
                status: WorkspaceDoctorStatus::Error,
                message: format!("cannot inspect provider '{provider}' for crew '{name}': {error}"),
                remediation: Some("Repair executor storage, then rerun `orbit doctor`.".to_string()),
                call: None,
                duration_ms: 0,
            },
        }
    }).collect()
}

/// The enabled crews normal workflow routing can select: the default lane
/// plus every weighted entry of a complexity pool, which system work draws
/// from too. `Err` carries
/// the row message when a pool cannot be resolved.
pub(super) fn routed_crew_names(
    config: &ResolvedConfig,
) -> Result<std::collections::BTreeSet<String>, String> {
    let mut names = std::collections::BTreeSet::new();
    if let Some(name) = &config.default_crew
        && routing_selects_crew(config, name)
    {
        names.insert(name.clone());
    }
    for (complexity, entries) in [
        ("low", &config.complexity_crews.low),
        ("medium", &config.complexity_crews.medium),
        ("hard", &config.complexity_crews.hard),
        ("xhard", &config.complexity_crews.xhard),
    ] {
        if let Some(entries) = entries {
            let pool = canonical_crew_pool(
                entries,
                &config.crews,
                &format!("workflow.{complexity}_complexity_crews"),
            )
            .map_err(|error| format!("cannot inspect {complexity} crew pool: {error}"))?;
            names.extend(
                pool.entries
                    .into_iter()
                    .filter(|entry| entry.weight > 0)
                    // `<crew>@auto` runs the same crew at an effort each draw
                    // picks, so its provider and credentials are the base's.
                    .map(|entry| {
                        orbit_types::identity::auto_effort_base(&entry.name)
                            .unwrap_or(&entry.name)
                            .to_string()
                    })
                    .filter(|name| routing_selects_crew(config, name)),
            );
        }
    }
    Ok(names)
}

/// Provider readiness follows dispatch. A disabled crew is omitted. A name
/// absent from the registry stays included so the probe can report it missing.
fn routing_selects_crew(config: &ResolvedConfig, name: &str) -> bool {
    match orbit_types::identity::find_crew(name, &config.crews) {
        Some(crew) => crew.enabled,
        None => true,
    }
}

/// Whether a declared `host_os` excludes this host. An omitted declaration
/// runs everywhere, and an unknown host OS is outside every declared set.
fn unsupported_on_this_os(def: &ExecutorDef) -> bool {
    def.host_os
        .as_ref()
        .is_some_and(|hosts| !HostOs::current().is_some_and(|host| hosts.contains(&host)))
}

/// One warning per provider account an active drain excludes for failed
/// authentication: `provider-auth:claude`, or `provider-auth:claude/<crew>`
/// for a crew that sets `env` and so is its own account.
fn provider_auth_rows(runtime: &Run) -> Vec<WorkspaceDoctorResult> {
    match active_pull_auth_exclusions(runtime) {
        Ok(exclusions) => exclusions
            .into_iter()
            .map(|exclusion| WorkspaceDoctorResult {
                check_name: format!(
                    "provider-auth:{}",
                    provider_account_label(&exclusion.provider, exclusion.account.as_deref())
                ),
                status: WorkspaceDoctorStatus::Warning,
                message: exclusion.describe(),
                remediation: Some(exclusion.relogin_hint),
                call: None,
                duration_ms: 0,
            })
            .collect(),
        Err(error) => vec![WorkspaceDoctorResult {
            check_name: "provider-auth".into(),
            status: WorkspaceDoctorStatus::Warning,
            message: format!("could not inspect active drain authentication exclusions: {error}"),
            remediation: Some("Inspect the drain with `orbit run show`.".into()),
            call: None,
            duration_ms: 0,
        }],
    }
}

/// The `provider-limits` rows of `orbit doctor`.
fn provider_limit_rows(runtime: &crate::runtime::Host) -> Vec<WorkspaceDoctorResult> {
    provider_limit_findings(runtime)
        .into_iter()
        .map(|(_, row)| row)
        .collect()
}

/// [ORB-14698] One `provider-limits:<provider>` row per provider an enabled
/// crew uses, and [ORB-17288] one `provider-limits:<provider>/<crew>` row
/// per enabled crew that sets `env` and so is its own account, from the
/// host's provider-limit view: `warning` while a reading
/// gates it (window, use, gate deadline and skipped crews), `ok` below its threshold
/// or when `provider:off` has turned the gate off (the row says gating is
/// off), and `info` for a provider that reports no usage, whose limits Orbit
/// learns only from failures. The system and review lanes are not gated, so one
/// whose crew's provider is gated gets its own warning. Each row comes with
/// the provider it concerns; `None` for a row about every provider.
pub(super) fn provider_limit_findings(
    runtime: &crate::runtime::Host,
) -> Vec<(Option<String>, WorkspaceDoctorResult)> {
    let view = task::provider_limits_view(runtime, chrono::Utc::now());
    let now = view.as_of;
    let row = |check_name: String, status, message: String, remediation: Option<&str>| {
        WorkspaceDoctorResult {
            check_name,
            status,
            message,
            remediation: remediation.map(ToString::to_string),
            call: None,
            duration_ms: 0,
        }
    };
    if let Some(error) = &view.error {
        return vec![(
            None,
            row(
                "provider-limits".into(),
                WorkspaceDoctorStatus::Warning,
                format!(
                    "could not read this host's provider usage limits, so admission gates none: {error}"
                ),
                Some("Check the host store with `orbit doctor --deep`, then rerun `orbit doctor`."),
            ),
        )];
    }
    let mut rows = view
        .providers
        .iter()
        .map(|provider| {
            let label = provider.label();
            let check_name = format!("provider-limits:{label}");
            let readings = view
                .provider_readings(&provider.provider, provider.account.as_deref())
                .collect::<Vec<_>>();
            let mut finding = if provider.gated {
                let gated = readings
                    .iter()
                    .filter(|reading| reading.gated)
                    .map(|reading| reading.skipped_line(now))
                    .collect::<Vec<_>>();
                row(
                    check_name,
                    WorkspaceDoctorStatus::Warning,
                    gated.join("; "),
                    Some(
                        "Admission retries these crews after the gate deadline above (at the \
                         calculated spend expiry for a ledger budget reading, the reset or \
                         lifetime for an exhausted reading, or the earlier of reset/lifetime \
                         and six hours after a non-exhausted reading is observed (for a stored \
                         reading, so a run can refresh usage)). To run closer to the limit, raise \
                         `workflow.provider_limit_overrides` for this provider (or crew account), \
                         or set it to `off` to record readings without gating.",
                    ),
                )
            } else if provider.threshold.is_off() {
                let described = readings
                    .iter()
                    .map(|reading| reading.describe(now))
                    .collect::<Vec<_>>()
                    .join(", ");
                let message = if described.is_empty() {
                    format!("{label}: gating is off")
                } else {
                    format!("{label}: gating is off: {described}")
                };
                row(
                    check_name,
                    WorkspaceDoctorStatus::Ok,
                    message,
                    Some(
                        "Readings are still recorded. A run that fails on a usage limit still \
                         holds the task. Remove this provider's `off` override to gate again.",
                    ),
                )
            } else if !provider.reports_usage && readings.is_empty() {
                row(
                    check_name,
                    WorkspaceDoctorStatus::Info,
                    format!("{label}: no usage signal; Orbit learns limits from failures"),
                    None,
                )
            } else if readings.is_empty() {
                row(
                    check_name,
                    WorkspaceDoctorStatus::Ok,
                    format!(
                        "{label}: no live usage reading; its crews are skipped at {}% of a window",
                        provider.threshold
                    ),
                    None,
                )
            } else {
                row(
                    check_name,
                    WorkspaceDoctorStatus::Ok,
                    format!(
                        "{label} below its {}% limit: {}",
                        provider.threshold,
                        readings
                            .iter()
                            .map(|reading| reading.describe(now))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    None,
                )
            };
            finding
                .message
                .push_str(&format!("; pressure {}", provider.usage.describe(now)));
            (Some(provider.provider.clone()), finding)
        })
        .collect::<Vec<_>>();
    rows.extend(view.ungated_lanes.iter().map(|lane| {
        (
            Some(lane.provider.clone()),
            row(
                format!("provider-limits:{}", lane.setting),
                WorkspaceDoctorStatus::Warning,
                format!(
                    "{} '{}' uses {}, whose delivery gate is active until {}; this lane is not \
                     gated, so its runs may fail while the limit stands",
                    lane.setting,
                    lane.crew,
                    lane.provider,
                    task::short_time(lane.until, now),
                ),
                Some(
                    "Wait until the limit clears (the gate expires or the provider resets), or \
                     point this setting at a crew on another provider meanwhile.",
                ),
            ),
        )
    }));
    rows
}

fn mcp_registration_row(
    probe: &Probe<'_>,
    home_dir: Option<&std::path::Path>,
) -> WorkspaceDoctorResult {
    let runtime = probe.runtime;
    let workspace_id = runtime
        .base()
        .workspace_runtime_binding()
        .map(|binding| binding.logical_workspace_id.clone())
        .or_else(|| runtime.base().workspace_id().ok());
    let clients = probe.host.registered_mcp_clients(
        &runtime.base().paths().repo_root,
        workspace_id.as_deref(),
        home_dir,
        probe.env,
    );
    if clients.is_empty() {
        WorkspaceDoctorResult {
            check_name: "mcp-registration".to_string(),
            status: WorkspaceDoctorStatus::Warning,
            message: "no Orbit MCP client registration found for this workspace".to_string(),
            remediation: Some("Run `orbit mcp init --auto` in this workspace, or configure a client with `orbit mcp init --client <client>`.".to_string()),
            call: None,
            duration_ms: 0,
        }
    } else {
        WorkspaceDoctorResult {
            check_name: "mcp-registration".to_string(),
            status: WorkspaceDoctorStatus::Ok,
            message: format!(
                "Orbit MCP registered in: {} (connection not checked)",
                clients.join(", ")
            ),
            remediation: None,
            call: None,
            duration_ms: 0,
        }
    }
}

/// Whether the OS sweep-clock unit invokes this binary [ORB-12244].
fn clock_unit_row(global_root: &std::path::Path) -> WorkspaceDoctorResult {
    match inspect_clock_unit() {
        Ok(inspection) => {
            let mut row = clock_unit_row_from_inspection(&inspection);
            if !matches!(inspection.verdict, ClockUnitVerdict::NoUnitInstalled) {
                // A matching unit file does not mean the timer is armed.
                // `orbit clock status` treats an operator pause as healthy;
                // this row does not, because sweeps are not running.
                apply_clock_manager_readiness(&mut row, global_root);
            }
            add_clock_hold(&mut row, global_root);
            row
        }
        Err(error) => WorkspaceDoctorResult {
            check_name: "clock-unit".to_string(),
            status: WorkspaceDoctorStatus::Warning,
            message: format!("could not inspect the sweep clock unit: {error}"),
            remediation: Some(
                "Fix the home-directory or unit-file error named above, then rerun `orbit doctor`."
                    .to_string(),
            ),
            call: None,
            duration_ms: 0,
        },
    }
}

/// Fold native timer readiness into a clock-unit row that already has a unit.
fn apply_clock_manager_readiness(row: &mut WorkspaceDoctorResult, global_root: &std::path::Path) {
    use crate::app::routine::{clock_status, doctor_clock_not_running_issue};

    let status = match clock_status(global_root) {
        Ok(status) => status,
        Err(error) => {
            note_clock_enable(
                row,
                &format!("could not verify the sweep timer is enabled and active: {error}"),
            );
            return;
        }
    };
    if let Some(issue) = status.health_issue.clone() {
        if row.status != WorkspaceDoctorStatus::Error {
            row.status = WorkspaceDoctorStatus::Warning;
        }
        row.message.push_str(&format!("; {issue}"));
        if !issue.contains("orbit clock enable") {
            row.remediation = Some(
                "Inspect `orbit clock status` and the sweep service log, then run `orbit clock repair`."
                    .into(),
            );
        }
    }
    if let Some(issue) = doctor_clock_not_running_issue(&status, global_root) {
        if row.message.contains("orbit clock enable") {
            if row.status != WorkspaceDoctorStatus::Error {
                row.status = WorkspaceDoctorStatus::Warning;
            }
            ensure_clock_enable_remediation(row);
        } else {
            note_clock_enable(row, &issue);
        }
    }
}

fn note_clock_enable(row: &mut WorkspaceDoctorResult, issue: &str) {
    if row.status != WorkspaceDoctorStatus::Error {
        row.status = WorkspaceDoctorStatus::Warning;
    }
    row.message.push_str(&format!("; {issue}"));
    ensure_clock_enable_remediation(row);
}

fn ensure_clock_enable_remediation(row: &mut WorkspaceDoctorResult) {
    const FIX: &str = "Run `orbit clock enable` to enable the sweep clock and verify it is active.";
    row.remediation = Some(match row.remediation.take() {
        Some(existing) if existing.contains("orbit clock enable") => existing,
        Some(existing) => format!("{existing} {FIX}"),
        None => FIX.to_string(),
    });
}

/// Clock ticks upgrade admission refused since the clock last ran
/// [ORB-15260]. A tick refused outright, because a breaking migration cannot
/// run beside the live processes, stops routines and worktree GC until they
/// exit; one held behind another live generation resumes on its own.
fn add_clock_hold(row: &mut WorkspaceDoctorResult, global_root: &std::path::Path) {
    let hold = match orbit_common::fs::generation::clock_generation_hold(global_root) {
        Ok(Some(hold)) => hold,
        Ok(None) => return,
        Err(error) => {
            if row.status == WorkspaceDoctorStatus::Ok {
                row.status = WorkspaceDoctorStatus::Warning;
            }
            row.message
                .push_str(&format!("; could not read the clock hold record: {error}"));
            return;
        }
    };
    let run = format!(
        "{} clock tick(s) since {} (latest {})",
        hold.refused_ticks,
        hold.started_at.to_rfc3339(),
        hold.last_refused_at.to_rfc3339()
    );
    match hold.refusal {
        Some(refusal) => {
            row.status = WorkspaceDoctorStatus::Error;
            row.message.push_str(&format!(
                "; upgrade admission refused {run}, so scheduled routines and worktree GC are \
                 not running: {refusal}"
            ));
            row.remediation = Some(
                "Let the Orbit processes the refusal names finish, or stop them through their \
                 owners (cancel a drain's run); the next tick then runs this binary."
                    .into(),
            );
        }
        None => {
            if row.status != WorkspaceDoctorStatus::Error {
                row.status = WorkspaceDoctorStatus::Warning;
            }
            row.message.push_str(&format!(
                "; {run} waited behind another live executable generation"
            ));
        }
    }
}

fn clock_unit_row_from_inspection(inspection: &ClockUnitInspection) -> WorkspaceDoctorResult {
    use crate::app::routine::ClockUnitVerdict;

    let status = match inspection.verdict {
        ClockUnitVerdict::Matching => WorkspaceDoctorStatus::Ok,
        ClockUnitVerdict::NoUnitInstalled => WorkspaceDoctorStatus::Skipped,
        ClockUnitVerdict::PathMismatch
        | ClockUnitVerdict::InvocationMismatch
        | ClockUnitVerdict::SafetyMismatch { .. }
        | ClockUnitVerdict::Unrunnable { .. } => WorkspaceDoctorStatus::Warning,
        ClockUnitVerdict::VersionMismatch => WorkspaceDoctorStatus::Error,
    };
    WorkspaceDoctorResult {
        check_name: "clock-unit".to_string(),
        status,
        message: inspection.doctor_message(),
        remediation: inspection.doctor_remediation(),
        call: None,
        duration_ms: 0,
    }
}
