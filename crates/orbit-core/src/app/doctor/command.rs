use super::*;
use crate::app::task;
use crate::app::task::resolve_pilot_note_at;
use crate::runtime::Run;

/// Warn when the volume holding `.orbit` has less than this many free bytes.
pub(super) const DISK_WARN_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB

/// Fail when the volume holding `.orbit` has less than this many free bytes.
pub(super) const DISK_FAIL_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB

/// Warn when less than this percentage of the volume is free.
pub(super) const DISK_WARN_PCT: f64 = 5.0;

/// Fail when less than this percentage of the volume is free.
pub(super) const DISK_FAIL_PCT: f64 = 1.0;

/// The workspace checks, in report order. Individual checks never abort the
/// diagnosis: probe failures surface as `Warning`/`Error` rows and absent
/// subsystems as `Skipped`.
pub(crate) const WORKSPACE_PROBES: &[DoctorProbe] = &[
    DoctorProbe::many("config", |probe| doctor_check_config(probe.runtime.base())),
    DoctorProbe::many("retired-config-keys", |probe| {
        super::retired_config::doctor_check_retired_config_keys(probe.runtime.base())
    }),
    DoctorProbe::many("retired-scripts", |probe| {
        super::retired_config::doctor_check_retired_scripts(probe.runtime.base())
    }),
    DoctorProbe::one("database", |probe| {
        doctor_check_database(probe.runtime.base(), probe.deep, probe.host)
    }),
    DoctorProbe::one("disk-space", |probe| {
        doctor_check_disk_space(probe.runtime.base())
    }),
    DoctorProbe::one("search-index", |probe| {
        doctor_check_search_index(probe.runtime.stored())
    })
    .slow(),
    DoctorProbe::one("stale-locks", |probe| {
        doctor_check_stale_locks(probe.runtime.base())
    }),
    DoctorProbe::one("job-runs", |probe| {
        doctor_check_job_runs(probe.runtime.stored())
    }),
    DoctorProbe::one("pull-settlements", |probe| {
        doctor_check_pull_settlements(probe.runtime.stored())
    }),
    DoctorProbe::one("pull-protocol", |probe| {
        doctor_check_pull_protocol(probe.runtime.host())
    }),
    DoctorProbe::one("pull-gates", |probe| {
        doctor_check_pull_gates(probe.runtime.host())
    }),
    DoctorProbe::one("task-reservations", |probe| {
        doctor_check_task_reservations(probe.runtime.stored())
    }),
    DoctorProbe::one("audit-reservations", |probe| {
        super::audit_reservation::doctor_check_audit_reservations(probe.runtime.host())
    }),
    DoctorProbe::one("task-relations", |probe| {
        doctor_check_task_relations(probe.runtime.base())
    })
    .slow(),
    DoctorProbe::one("infra-blocked-tasks", |probe| {
        doctor_check_infra_blocked_tasks(probe.runtime.stored())
    }),
    DoctorProbe::one("blocked-task-recovery", |probe| {
        doctor_check_blocked_task_recovery(probe.runtime.stored())
    }),
    DoctorProbe::one("automation-consumers", |probe| {
        doctor_check_stalled_automation(probe.runtime)
    }),
    DoctorProbe::one("routine-freshness", |probe| {
        doctor_check_routine_freshness(probe.runtime.base(), probe.host)
    })
    .slow(),
    DoctorProbe::one("review", |probe| doctor_check_review(probe.runtime)),
    DoctorProbe::one("council", |probe| doctor_check_council(probe.runtime)),
    DoctorProbe::one("forge-remote", |probe| {
        doctor_check_forge_remote(probe.runtime.base())
    }),
    DoctorProbe::one("host-shutdown", |probe| {
        doctor_check_host_shutdown(probe.runtime.host())
    }),
    DoctorProbe::many("env-pass", |probe| {
        doctor_check_env_pass(probe.runtime, probe.env, probe.host)
    }),
    DoctorProbe::one("env-pass-dropped", |probe| {
        super::dropped_credential::doctor_check_dropped_credentials(probe.runtime.base(), probe.env)
    }),
    DoctorProbe::one("claude-worker-token", |probe| {
        super::worker_token::doctor_check_claude_worker_token(probe.runtime.base())
    }),
    DoctorProbe::one("validation-env", |probe| {
        doctor_check_validation_env(probe.runtime.base())
    }),
    DoctorProbe::one("mid-run-steering", |probe| {
        doctor_check_mid_run_steering(probe.runtime.host())
    }),
    DoctorProbe::one("pilot-notes", |probe| {
        const CHECK: &str = "pilot-notes";
        let runtime = probe.runtime;
        let settings = runtime.base().pilot_note_settings();
        if settings.is_empty() {
            return check(
                CHECK,
                WorkspaceDoctorStatus::Skipped,
                "no [workflow.pilot_notes] configured".to_string(),
            );
        }
        let branch = runtime.base().workspace_base_branch();
        let revision = match task::workspace_base_revision(runtime.base()) {
            Ok(revision) => revision,
            Err(reason) => {
                let details = settings
                    .entries()
                    .map(|(label, path)| format!("{label} ({path}): {reason}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                return actionable_check(
                    CHECK,
                    WorkspaceDoctorStatus::Warning,
                    format!("cannot resolve base branch '{branch}' for pilot notes: {details}"),
                    format!(
                        "Ensure base branch '{branch}' resolves to a commit containing each mapped \
                         instruction file, or update [workflow.pilot_notes] in config.toml."
                    ),
                );
            }
        };
        let short_rev = revision.get(..12).unwrap_or(&revision);
        let mut findings = Vec::new();
        for (label, path) in settings.entries() {
            if let Err(reason) =
                resolve_pilot_note_at(&runtime.base().paths().repo_root, &revision, label, path)
            {
                findings.push(format!("{label} ({path}): {reason}"));
            }
        }
        if findings.is_empty() {
            check(
                CHECK,
                WorkspaceDoctorStatus::Ok,
                format!(
                    "{} pilot note instruction file(s) readable at {short_rev} ({branch})",
                    settings.len()
                ),
            )
        } else {
            actionable_check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                format!(
                    "{} pilot note file(s) unusable at {short_rev} ({branch}): {}",
                    findings.len(),
                    findings.join("; ")
                ),
                format!(
                    "Commit a non-empty UTF-8 file of at most 4 KiB at each path on '{branch}', \
                     or switch off the affected [workflow.pilot_notes.<label>] entry in config.toml."
                ),
            )
        }
    }),
    DoctorProbe::one("orphan-task-stores", |probe| {
        doctor_check_orphan_task_stores(probe.runtime.base(), probe.host)
    }),
    DoctorProbe::one("tracked-orbit-files", |probe| {
        doctor_check_tracked_orbit_files(probe.runtime.base())
    }),
    DoctorProbe::one("plugin-load", |probe| {
        doctor_check_plugin_load(probe.runtime.host())
    }),
    DoctorProbe::one("plugin-files", |probe| {
        doctor_check_plugin_files(probe.runtime.host())
    }),
    DoctorProbe::one("plugin-builds", |probe| {
        doctor_check_plugin_builds(probe.runtime.host())
    }),
    DoctorProbe::one("store-retention", |probe| {
        doctor_check_store_retention(probe.runtime.stored())
    })
    .slow()
    .deep_only(),
    DoctorProbe::one("worktree-reclaim", |probe| {
        doctor_check_worktree_reclaim(probe.runtime)
    })
    .slow(),
    DoctorProbe::many("task-bundles", |probe| {
        doctor_check_unpublished_bundle_dirs(probe.runtime.base()).into()
    })
    .slow(),
    DoctorProbe::many("artifacts", |probe| {
        doctor_check_definition_artifacts(probe.runtime.host())
    }),
    DoctorProbe::many("seeding-policy", |probe| {
        super::seeding::doctor_check_seeding_policy(probe.runtime.base())
    }),
];

/// Outcome of one workspace doctor check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceDoctorStatus {
    /// Check passed.
    Ok,
    /// Something is off but the workspace remains usable.
    Warning,
    /// The workspace is unhealthy; `orbit doctor` exits nonzero.
    Error,
    /// The subsystem is absent (fresh workspace) — nothing to check.
    Skipped,
    /// A fact about the setup, neither a pass nor a problem: what Orbit can
    /// and cannot observe here.
    Info,
}

/// A remediation that is one Orbit call: the command its text names, and
/// the registered tool and complete input that make the same call. The
/// dashboard's Doctor page runs it as the operator in place of copying
/// `command` (operator acts §9, stage 8).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RemediationCall {
    /// The command exactly as the remediation text quotes it.
    pub command: String,
    /// Registered tool name.
    pub tool: String,
    /// The tool's complete input.
    pub input: serde_json::Value,
}

/// One row of `orbit doctor` output.
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceDoctorResult {
    /// Stable check identifier (e.g. `config`, `database`, `disk-space`).
    pub check_name: String,
    /// Pass/warn/fail/skip outcome.
    pub status: WorkspaceDoctorStatus,
    /// Human-readable detail line.
    pub message: String,
    /// Exact repair command or explicit manual next step for warning/error rows.
    pub remediation: Option<String>,
    /// The Orbit call the remediation names, when the remediation is that
    /// one call with its complete input; a remediation that needs judgement,
    /// a typed value or several commands has none and stays text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<RemediationCall>,
    /// Wall-clock duration of the probe in milliseconds. Rows from one probe share its duration.
    pub duration_ms: u64,
}

impl WorkspaceDoctorResult {
    /// Build a doctor row before the runner stamps its duration or a caller
    /// attaches a structured remediation call.
    pub fn new(
        check_name: impl Into<String>,
        status: WorkspaceDoctorStatus,
        message: String,
        remediation: Option<String>,
    ) -> Self {
        Self {
            check_name: check_name.into(),
            status,
            message,
            remediation,
            call: None,
            duration_ms: 0,
        }
    }

    /// Measure a single diagnostic, including unsuccessful or skipped outcomes.
    pub fn timed(probe: impl FnOnce() -> Self) -> Self {
        let start = std::time::Instant::now();
        let mut row = probe();
        row.duration_ms = elapsed_ms(start);
        row
    }

    /// Measure a probe that expands into several rows (for example config findings).
    /// Each row reports the shared probe duration, so these values are not additive.
    pub fn timed_many<I: IntoIterator<Item = Self>>(probe: impl FnOnce() -> I) -> Vec<Self> {
        let start = std::time::Instant::now();
        let mut rows = probe().into_iter().collect::<Vec<_>>();
        let duration_ms = elapsed_ms(start);
        for row in &mut rows {
            row.duration_ms = duration_ms;
        }
        rows
    }

    /// This row with `call`, the one Orbit call its remediation names.
    pub(super) fn with_call(mut self, call: RemediationCall) -> Self {
        self.call = Some(call);
        self
    }
}

/// Outcome of `--fix-orphan-task-stores`, split by whether a removed
/// partition held task bundles, so the operator-facing report never calls a
/// populated partition empty [ORB-12144].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrphanTaskStoreRemoval {
    /// Empty partitions removed — deleting these cost no task data.
    pub empty_partitions: usize,
    /// Populated partitions removed because their bound checkout was
    /// confirmed gone.
    pub populated_partitions: usize,
    /// Task bundles destroyed by removing `populated_partitions`.
    pub task_bundles: usize,
}

/// One read-only doctor check. The check is a plain function, so a caller can
/// run each probe on its own thread and bound its time, as the dashboard does.
#[derive(Clone, Copy)]
pub struct DoctorProbe {
    /// The check name its row carries, or the shared prefix of a probe that
    /// expands into several rows. Names the probe when it cannot report.
    pub name: &'static str,
    check: ProbeCheck,
    /// Walks a large tree or reads every task, so `run_doctor_report` starts it
    /// before cheap probes and the `orbit attention` doctor read excludes it.
    slow: bool,
    /// Deferred by a short human report after measuring this probe on a real host.
    pub(super) deep_only: bool,
    /// The operator's `orbit doctor` runs it, so its check may make GitHub
    /// requests.
    operator_run: bool,
}

impl DoctorProbe {
    pub(crate) const fn one(
        name: &'static str,
        check: fn(&Probe<'_>) -> WorkspaceDoctorResult,
    ) -> Self {
        Self {
            name,
            check: ProbeCheck::One(check),
            slow: false,
            deep_only: false,
            operator_run: false,
        }
    }

    pub(crate) const fn many(
        name: &'static str,
        check: fn(&Probe<'_>) -> Vec<WorkspaceDoctorResult>,
    ) -> Self {
        Self {
            name,
            check: ProbeCheck::Many(check),
            slow: false,
            deep_only: false,
            operator_run: false,
        }
    }

    /// Mark a probe whose cost grows with the workspace (a tree walk or a scan
    /// of every task), so `run_doctor_report` starts it early and `orbit
    /// attention` excludes it from its doctor read.
    pub(crate) const fn slow(self) -> Self {
        Self { slow: true, ..self }
    }

    pub(super) const fn deep_only(self) -> Self {
        Self {
            deep_only: true,
            ..self
        }
    }

    /// Whether `run_doctor_report` starts this probe early and `orbit attention`
    /// excludes it from its doctor read.
    pub(crate) const fn is_slow(&self) -> bool {
        self.slow
    }

    /// This probe as the operator's `orbit doctor` runs it, the only run
    /// whose checks may make GitHub requests.
    pub(crate) const fn for_operator(self) -> Self {
        Self {
            operator_run: true,
            ..self
        }
    }

    /// Run the check and time it. `deep` scans every database page; only the
    /// database probe reads it. No check makes a GitHub request unless the
    /// probe runs for the operator.
    pub fn run(
        &self,
        runtime: &Run,
        env: &orbit_common::Env,
        deep: bool,
        host: &dyn Host,
    ) -> Vec<WorkspaceDoctorResult> {
        let probe = Probe {
            runtime,
            env,
            deep,
            host,
            operator_run: self.operator_run,
        };
        let rows = match self.check {
            ProbeCheck::One(check) => vec![WorkspaceDoctorResult::timed(|| check(&probe))],
            ProbeCheck::Many(check) => WorkspaceDoctorResult::timed_many(|| check(&probe)),
        };
        if self.operator_run
            && let Some(row) = rows.first()
        {
            tracing::debug!(
                target: "orbit.doctor.probe",
                check = self.name,
                duration_ms = row.duration_ms,
                "doctor check finished"
            );
        }
        rows
    }
}

/// What one probe reads: the workspace runtime, the caller's environment,
/// whether to scan every database page, the host reads above this crate, and
/// whether the operator ran `orbit doctor`, the only run whose checks may make
/// GitHub requests.
pub(crate) struct Probe<'a> {
    pub(crate) runtime: &'a Run,
    pub(crate) env: &'a orbit_common::Env,
    pub(crate) deep: bool,
    pub(crate) host: &'a dyn Host,
    pub(crate) operator_run: bool,
}

#[derive(Clone, Copy)]
enum ProbeCheck {
    One(fn(&Probe<'_>) -> WorkspaceDoctorResult),
    Many(fn(&Probe<'_>) -> Vec<WorkspaceDoctorResult>),
}

/// Clear stale lock records while preserving locks held by live processes.
pub fn remove_stale_lock_files(paths: &WorkspacePaths) -> Result<usize, OrbitError> {
    let mut cleared = 0;
    for path in collect_lock_files(paths) {
        if remove_stale_lock_file(&path)? {
            cleared += 1;
        }
    }
    Ok(cleared)
}

/// Remove retired graph state from the local and shared workspace roots.
pub fn remove_retired_graph_state(
    local_root: &Path,
    shared_root: &Path,
) -> Result<usize, OrbitError> {
    let targets = [
        (local_root, Path::new("graph")),
        (shared_root, Path::new("knowledge/graph")),
    ];
    let mut removed = 0;
    for (root, relative) in targets {
        if remove_workspace_subtree(root, relative)? {
            removed += 1;
        }
    }
    Ok(removed)
}

fn elapsed_ms(start: std::time::Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub(super) fn check(
    name: &str,
    status: WorkspaceDoctorStatus,
    message: String,
) -> WorkspaceDoctorResult {
    let remediation = matches!(
        status,
        WorkspaceDoctorStatus::Warning | WorkspaceDoctorStatus::Error
    )
    .then(|| {
        "Address the condition named in the diagnostic details, then rerun `orbit doctor`."
            .to_string()
    });
    WorkspaceDoctorResult::new(name, status, message, remediation)
}

/// `orbit auto-task disable <name>` as its call: the checked toggle,
/// bound to the definition being enabled now.
pub(super) fn auto_task_off_call(
    runtime: &crate::runtime::Base,
    name: &str,
) -> Option<RemediationCall> {
    Some(RemediationCall {
        command: format!("orbit auto-task disable {name}"),
        tool: "orbit.auto_task".to_string(),
        input: serde_json::json!({
            "action": "update",
            "name": name,
            "enabled": false,
            "expected_enabled": true,
            "workspace": runtime.workspace_id().ok()?,
        }),
    })
}

pub(super) fn actionable_check(
    name: &str,
    status: WorkspaceDoctorStatus,
    message: String,
    remediation: String,
) -> WorkspaceDoctorResult {
    WorkspaceDoctorResult::new(name, status, message, Some(remediation))
}

/// The workspace doctor rows the attention read reports as `host_unhealthy`,
/// for a kernel a workspace catalog hands back.
///
/// Every workspace probe runs except those marked slow: a probe whose cost
/// grows with the host's history (a size scan of the whole store per
/// workspace partition, a tree walk, a read of every task) belongs to
/// `orbit doctor`, not to a read an operator or the federated mux polls. On a
/// long-lived host those probes cost most of the read: the store-retention
/// scan alone outran the federated fan-out budget.
pub fn attention_workspace_doctor(
    runtime: &Run,
    env: &Env,
    host: &dyn Host,
) -> Result<Vec<WorkspaceDoctorResult>, OrbitError> {
    Ok(WORKSPACE_PROBES
        .iter()
        .filter(|probe| !probe.is_slow())
        .flat_map(|probe| probe.run(runtime, env, false, host))
        .collect())
}
