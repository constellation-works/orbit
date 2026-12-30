use orbit_common::protocol::yaml::parse_routine_yaml;
use std::fs;

use super::system::human_bytes;
use super::*;
use crate::app::gc;
use crate::app::plugin::{plugin_build_doctor, plugin_file_doctor};
use crate::app::run::list_stale_task_reservations;
use crate::app::run::pr_forge_refusal;
use crate::app::search::search_index_coverage;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::plugin::refused_claim_json;
use crate::runtime::plugin::sandbox_mask::plugin_trees_masked;

/// Store file size above which `orbit doctor` warns without store GC: 1 GiB.
/// A host store past this with store GC disabled is worth a warning; a normal
/// fixture store is not.
///
/// The former `retention.store_warn_bytes` default, fixed when the key was removed [ORB-22808].
const STORE_WARN_BYTES: u64 = 1024 * 1024 * 1024;

struct StoreGcRoutine {
    enabled: bool,
    name: Option<String>,
}

pub(super) fn doctor_check_worktree_reclaim(runtime: &Run) -> WorkspaceDoctorResult {
    const CHECK: &str = "worktree-reclaim";
    if !runtime.base().paths().repo_root.join(".git").exists() {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Skipped,
            "not a git checkout".into(),
        );
    }
    match gc::reclaimable_worktrees(runtime) {
        Ok(result) if result.bytes_reclaimed > 10 * 1024 * 1024 * 1024 => actionable_check(
            CHECK, WorkspaceDoctorStatus::Warning,
            format!("{} reclaimable in kept run worktrees and host validation output", human_bytes(result.bytes_reclaimed)),
            "Inspect `orbit gc worktrees --reclaim`; run `ORBIT_OPERATOR=1 orbit gc worktrees --reclaim --confirm` to reclaim declared output.".into(),
        ),
        Ok(result) => check(CHECK, WorkspaceDoctorStatus::Ok,
            format!("{} reclaimable in kept run worktrees and host validation output", human_bytes(result.bytes_reclaimed))),
        Err(error) => check(CHECK, WorkspaceDoctorStatus::Warning,
            format!("cannot inspect kept worktree output: {error}")),
    }
}

/// Each installed plugin whose record this host refuses to load, with how long
/// the refusal has stood. Its tools are absent rather than failing, so nothing
/// else on the host names the cause.
pub(super) fn doctor_check_plugin_load(runtime: &Host) -> WorkspaceDoctorResult {
    const CHECK: &str = "plugin-load";
    let load = runtime.plugin_load();
    if load.installed.is_empty() {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Skipped,
            "no plugin is installed on this host".to_string(),
        );
    }
    let refused = load
        .registered
        .iter()
        .filter(|entry| !entry.grants_authorized)
        .collect::<Vec<_>>();
    if refused.is_empty() {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Ok,
            "no installed plugin's record is refused".to_string(),
        );
    }
    // The refusal stands whether or not its history can be read.
    let standing = runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .and_then(|snapshot| snapshot.plugin_load_refusal().standing())
        .unwrap_or_default();
    let message = refused
        .iter()
        .map(|entry| {
            let reason = entry.diagnostic.as_deref().unwrap_or_default();
            // An earlier claim refused in the same words stays standing
            // beside this one, so the installed row's claim picks the span.
            let claim = load
                .installed
                .iter()
                .find(|installed| installed.name == entry.name)
                .map(refused_claim_json);
            let since = standing
                .iter()
                .find(|refusal| {
                    refusal.reason.plugin_name == entry.name
                        && refusal.reason.message == reason
                        && Some(&refusal.reason.claim_json) == claim.as_ref()
                })
                .map(|refusal| {
                    format!(
                        " (refused since {}, last at {}, {} load(s))",
                        refusal.first_seen_at.to_rfc3339(),
                        refusal.last_seen_at.to_rfc3339(),
                        refusal.refused_loads
                    )
                })
                .unwrap_or_default();
            format!("{reason}{since}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    actionable_check(
        CHECK,
        WorkspaceDoctorStatus::Warning,
        message,
        "Take the step each refused plugin names, then rerun `orbit doctor`.".to_string(),
    )
}

/// The plugin section's source-built rows: each plugin this host built from
/// source at install time, with its command, consent, profile and artifact
/// digest, and any drift `orbit plugin doctor` finds in those builds.
pub(super) fn doctor_check_plugin_builds(runtime: &Host) -> WorkspaceDoctorResult {
    let rows = match plugin_build_doctor(runtime) {
        Ok(rows) => rows,
        Err(error) => {
            return check(
                "plugin-builds",
                WorkspaceDoctorStatus::Warning,
                format!("cannot inspect source-built plugins: {error}"),
            );
        }
    };
    if rows.is_empty() {
        return check(
            "plugin-builds",
            WorkspaceDoctorStatus::Skipped,
            "no plugin on this host was built from source".to_string(),
        );
    }
    let findings = rows.iter().filter(|row| !row.intentional).count();
    let message = rows
        .iter()
        .map(|row| format!("{}: {}", row.plugin, row.message))
        .collect::<Vec<_>>()
        .join("\n");
    if findings == 0 {
        return check("plugin-builds", WorkspaceDoctorStatus::Ok, message);
    }
    actionable_check(
        "plugin-builds",
        WorkspaceDoctorStatus::Warning,
        message,
        "Take the step each source-built plugin row names, then rerun `orbit plugin doctor`."
            .to_string(),
    )
}

/// Plugins whose grant records no digest of their files, and programs outside
/// a plugin's folder that changed after they were granted. These plugins keep
/// running; followed programs with refused or unreadable targets are also reported.
pub(super) fn doctor_check_plugin_files(runtime: &Host) -> WorkspaceDoctorResult {
    const CHECK: &str = "plugin-files";
    if runtime.plugin_load().installed.is_empty() {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Skipped,
            "no plugin is installed on this host".to_string(),
        );
    }
    if plugin_trees_masked(&runtime.base().global_root()) {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Skipped,
            "plugin grant records are not visible from an agent sandbox".to_string(),
        );
    }
    let rows = match plugin_file_doctor(runtime) {
        Ok(rows) => rows,
        Err(error) => {
            return check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                format!("cannot inspect the files plugin grants cover: {error}"),
            );
        }
    };
    if rows.is_empty() {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Ok,
            "no plugin file or program problems found".to_string(),
        );
    }
    actionable_check(
        CHECK,
        WorkspaceDoctorStatus::Warning,
        rows.into_iter()
            .map(|row| row.message)
            .collect::<Vec<_>>()
            .join("\n"),
        "Take the step each plugin names, then rerun `orbit doctor`.".to_string(),
    )
}

/// A workspace registered for PR delivery whose Git remotes name no network
/// host would fail every shipped task at `pr_open`; admission refuses those
/// tasks with the same verdict this row reports.
pub(super) fn doctor_check_forge_remote(runtime: &Base) -> WorkspaceDoctorResult {
    const CHECK: &str = "forge-remote";
    if runtime.automatic_delivery_ship_mode() != crate::ShipMode::Pr {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Skipped,
            "workspace is not registered for PR delivery; no forge remote needed".to_string(),
        );
    }
    match pr_forge_refusal(runtime) {
        None => check(
            CHECK,
            WorkspaceDoctorStatus::Ok,
            "PR delivery has a Git remote on a network host".to_string(),
        ),
        Some(refusal) => actionable_check(
            CHECK,
            WorkspaceDoctorStatus::Warning,
            refusal.to_string(),
            "Run `orbit workspace ship-mode local` to deliver locally, or add a Git remote on \
             your forge host. A single task can ship locally with the \
             `delivery:task_local_pipeline` tag."
                .to_string(),
        ),
    }
}

/// Warn when git still tracks files under `.orbit/`. Sync rewrites the
/// managed ignore block but never runs git; the operator untracks once.
pub(super) fn doctor_check_tracked_orbit_files(runtime: &Base) -> WorkspaceDoctorResult {
    let repo_root = &runtime.paths().repo_root;
    if !repo_root.join(".git").exists() {
        return check(
            "tracked-orbit-files",
            WorkspaceDoctorStatus::Skipped,
            "not a git checkout".to_string(),
        );
    }

    // `ls-files` is outside `run_git`'s admitted subcommands.
    let mut command = orbit_common::fs::git::sanitized_git_command(runtime.env(), repo_root);
    command
        .args(["ls-files", "--", ".orbit"])
        .env("GIT_OPTIONAL_LOCKS", "0");
    let output = orbit_common::process::run_bounded_capped(
        &mut command,
        orbit_common::fs::git::GIT_LOCAL_TIMEOUT,
        orbit_common::fs::git::GIT_OUTPUT_LIMIT,
    );

    match output {
        Ok(output) if output.status.success() => {
            let tracked = String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter(|line| !line.is_empty())
                .count();
            if tracked == 0 {
                check(
                    "tracked-orbit-files",
                    WorkspaceDoctorStatus::Ok,
                    "no tracked files under .orbit/".to_string(),
                )
            } else {
                actionable_check(
                    "tracked-orbit-files",
                    WorkspaceDoctorStatus::Warning,
                    format!(
                        "{tracked} tracked file(s) under .orbit/; .orbit/ is per-user state and should not be in git"
                    ),
                    "git rm -r --cached .orbit".to_string(),
                )
            }
        }
        Ok(output) => {
            let detail = String::from_utf8_lossy(&output.stderr);
            let detail = detail.trim();
            check(
                "tracked-orbit-files",
                WorkspaceDoctorStatus::Skipped,
                if detail.is_empty() {
                    "git ls-files failed".to_string()
                } else {
                    format!("git ls-files failed: {detail}")
                },
            )
        }
        Err(error) => check(
            "tracked-orbit-files",
            WorkspaceDoctorStatus::Skipped,
            format!("git ls-files could not run: {error}"),
        ),
    }
}

/// The resolved `workflow.mid_run_steering.*` settings, reported whatever
/// their value so an operator can see whether runs record steering
/// watermarks here.
pub(super) fn doctor_check_mid_run_steering(runtime: &Host) -> WorkspaceDoctorResult {
    let steering = runtime.mid_run_steering();
    check(
        "mid-run-steering",
        WorkspaceDoctorStatus::Ok,
        format!(
            "workflow.mid_run_steering.enabled = {}, max_rounds = {}; {}",
            steering.enabled,
            steering.max_rounds,
            if steering.enabled {
                "agent prompts record each run's steering watermark"
            } else {
                "agent prompts record no steering watermark"
            }
        ),
    )
}

/// Parse + validate the effective (workspace-over-global) `config.toml`.
pub(super) fn doctor_check_config(runtime: &Base) -> Vec<WorkspaceDoctorResult> {
    let path = match runtime.config_path() {
        Ok(path) => path,
        Err(error) => {
            return vec![check(
                "config",
                WorkspaceDoctorStatus::Error,
                format!("cannot select effective config: {error}"),
            )];
        }
    };
    match orbit_config::ResolvedConfig::load(
        runtime.env(),
        &orbit_config::ConfigRoots::new(runtime.global_root(), crate::runtime::data_root(runtime)),
    ) {
        Ok(config) => {
            let ignored = config.ignored_crew_properties.iter().map(|ignored| {
                actionable_check(
                    "config",
                    WorkspaceDoctorStatus::Warning,
                    ignored.warning_message(),
                    ignored.remediation(),
                )
            });
            let invalid_models = config.invalid_crew_models.iter().map(|invalid| {
                actionable_check(
                    "config",
                    WorkspaceDoctorStatus::Warning,
                    invalid.warning_message(),
                    invalid.remediation(),
                )
            });
            // A lane pointed at a disabled crew loads fine but refuses every
            // dispatch on that lane; say so before a run finds out.
            let disabled_lanes = config.disabled_lane_crews().into_iter().map(|lane| {
                actionable_check(
                    "config",
                    WorkspaceDoctorStatus::Warning,
                    lane.warning_message(),
                    lane.remediation(),
                )
            });
            let warnings = ignored
                .chain(invalid_models)
                .chain(disabled_lanes)
                .collect::<Vec<_>>();
            if warnings.is_empty() {
                vec![check(
                    "config",
                    WorkspaceDoctorStatus::Ok,
                    format!("valid ({})", path.display()),
                )]
            } else {
                warnings
            }
        }
        Err(error) => vec![check(
            "config",
            WorkspaceDoctorStatus::Error,
            format!("invalid ({}): {error}", path.display()),
        )],
    }
}

/// Cheap database/header and schema-ledger checks; full page integrity is opt-in.
///
/// Probes the configured database path with a fresh read-only handle, not the
/// runtime's cached one: diagnostics must observe a missing or replaced file
/// and must not repair or migrate it as a side effect.
pub(super) fn doctor_check_database(
    runtime: &Base,
    deep: bool,
    host: &dyn super::Host,
) -> WorkspaceDoctorResult {
    let store = match host
        .store_opener()
        .open_read_only(&runtime.persistence().audit_db)
    {
        Ok(store) => store,
        Err(error) => {
            return check(
                "database",
                WorkspaceDoctorStatus::Error,
                format!("cannot open store database: {error}"),
            );
        }
    };
    if deep && let Err(error) = store.quick_check() {
        return check(
            "database",
            WorkspaceDoctorStatus::Error,
            format!("integrity check failed: {error}"),
        );
    }
    let probe = if deep {
        "quick_check ok"
    } else {
        "database readable (integrity scan: orbit doctor --deep)"
    };
    match store.schema_version() {
        Ok(version) if version == SUPPORTED_SCHEMA_VERSION => check(
            "database",
            WorkspaceDoctorStatus::Ok,
            format!("{probe}; schema version {version} matches this binary"),
        ),
        Ok(version) if version < SUPPORTED_SCHEMA_VERSION => check(
            "database",
            WorkspaceDoctorStatus::Warning,
            format!(
                "{probe}; schema version {version} is behind this binary \
                 ({SUPPORTED_SCHEMA_VERSION}) — migrations apply on next store open"
            ),
        ),
        Ok(version) => check(
            "database",
            WorkspaceDoctorStatus::Error,
            format!(
                "schema version {version} is newer than this binary supports \
                 ({SUPPORTED_SCHEMA_VERSION}); upgrade orbit"
            ),
        ),
        Err(error) => check(
            "database",
            WorkspaceDoctorStatus::Warning,
            format!("{probe}; cannot read migration ledger: {error}"),
        ),
    }
}

/// Free space on the volume holding the workspace `.orbit` directory.
pub(super) fn doctor_check_disk_space(runtime: &Base) -> WorkspaceDoctorResult {
    let root = runtime.local_root();
    disk_space_check(&root)
}

/// Compare lexical index coverage with the workspace's local search corpus.
pub(super) fn doctor_check_search_index(runtime: &Stored) -> WorkspaceDoctorResult {
    match search_index_coverage(runtime) {
        Err(error) => check(
            "search-index",
            WorkspaceDoctorStatus::Warning,
            format!("cannot read search index: {error}"),
        ),
        Ok((stats, tasks)) => {
            let detail = format!(
                "{} chunks, {} indexed tasks / {tasks} stored tasks",
                stats.chunks, stats.tasks
            );
            if stats.tasks != tasks {
                actionable_check(
                    "search-index",
                    WorkspaceDoctorStatus::Warning,
                    detail,
                    "Run `orbit search reindex`, then rerun `orbit doctor`.".to_string(),
                )
            } else {
                check("search-index", WorkspaceDoctorStatus::Ok, detail)
            }
        }
    }
}

pub(super) fn doctor_check_stale_locks(runtime: &Base) -> WorkspaceDoctorResult {
    let lock_files = collect_lock_files(runtime.paths());
    let mut stale = Vec::new();
    for path in &lock_files {
        let Some(holder) = orbit_common::fs::io::read_file_lock_holder(path) else {
            continue;
        };
        if !process_is_alive(holder.pid) {
            stale.push(format!(
                "{} (dead pid {}, op: {}, since {})",
                path.display(),
                holder.pid,
                holder.label,
                holder.acquired_at
            ));
        }
    }
    if stale.is_empty() {
        check(
            "stale-locks",
            WorkspaceDoctorStatus::Ok,
            format!("{} lock file(s) scanned, none stale", lock_files.len()),
        )
    } else {
        actionable_check(
            "stale-locks",
            WorkspaceDoctorStatus::Warning,
            format!(
                "{} lock file(s) with dead holder records: {}",
                stale.len(),
                stale.join("; ")
            ),
            "Run `orbit doctor --fix-stale-locks`.".to_string(),
        )
    }
}

/// Active task reservations are diagnosed separately from filesystem lock
/// files. The runtime classifier deliberately ignores fresh/live/ambiguous
/// reservations and reports only owner/task states that prove inactivity.
pub(super) fn doctor_check_task_reservations(runtime: &Stored) -> WorkspaceDoctorResult {
    let stale = match list_stale_task_reservations(runtime) {
        Ok(stale) => stale,
        Err(error) => {
            return actionable_check(
                "task-reservations",
                WorkspaceDoctorStatus::Warning,
                format!("cannot inspect active task reservations: {error}"),
                "Resolve the store/runtime error, then rerun `orbit doctor`.".to_string(),
            );
        }
    };
    if stale.is_empty() {
        return check(
            "task-reservations",
            WorkspaceDoctorStatus::Ok,
            "no conclusively stale active task reservations".to_string(),
        );
    }
    let detail = stale
        .iter()
        .map(|reservation| {
            let tasks = if reservation.task_ids.is_empty() {
                "no associated tasks".to_string()
            } else {
                format!("tasks {}", reservation.task_ids.join(", "))
            };
            let owner = reservation
                .owner_run_id
                .as_deref()
                .map_or_else(|| "unowned".to_string(), |run_id| format!("run {run_id}"));
            format!(
                "{} ({tasks}, {owner}): {}",
                reservation.reservation_id, reservation.reason
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    actionable_check(
        "task-reservations",
        WorkspaceDoctorStatus::Warning,
        format!(
            "{} conclusively stale active task reservation(s): {detail}",
            stale.len()
        ),
        "Run `orbit doctor --fix-stale-task-locks`.".to_string(),
    )
}

/// Report host-wide store accounting separately from workspace retention.
pub(super) fn doctor_check_store_retention(runtime: &Stored) -> WorkspaceDoctorResult {
    const CHECK: &str = "store-retention";
    let overview = match gc::store_retention_overview(runtime) {
        Ok(overview) => overview,
        Err(error) => {
            return check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                format!("cannot measure reclaimable store space: {error}"),
            );
        }
    };
    let routine = match store_gc_routine(runtime.base()) {
        Ok(routine) => routine,
        Err(error) => {
            return check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                format!("cannot tell whether store GC is enabled: {error}"),
            );
        }
    };
    let holders = overview
        .largest_objects
        .iter()
        .map(|(name, bytes)| format!("{name} {}", human_bytes(*bytes)))
        .collect::<Vec<_>>()
        .join(", ");
    let candidate_and_free = overview
        .host_candidate_bytes
        .saturating_add(overview.store.freelist_bytes);
    let characterization = if candidate_and_free > overview.store.file_bytes / 2 {
        "candidate payload and free pages exceed half of the host store"
    } else if overview.host_recent_payload_bytes > overview.store.file_bytes / 2 {
        "recent retained payload exceeds half of the host store"
    } else {
        "neither candidate payload plus free pages nor recent payload accounts for half of the store; the reclaimable share of other pages is unknown"
    };
    let message = format!(
        "host store {} ({} free); host-wide older candidate payload {}, using this workspace's windows (excludes indexes); {characterization}; largest tables/indexes: {holders}. \
         Current workspace selected audit/run/journal payload {} (lower bound, excludes indexes and other tables); store-gc {}. \
         Reclaimable payload: host command audit and run audit for this workspace and unregistered partitions {} rows ({}) older than {} days; terminal run state for this workspace and unregistered partitions {} runs ({}) older than {} days; journal for this workspace and unregistered partitions {} rows ({}) older than {} days. \
         Workspace audit blobs: up to {} of {} may be reclaimable. Plan with `orbit gc audit`, `orbit gc runs`, and `orbit gc journal`.",
        human_bytes(overview.store.file_bytes),
        human_bytes(overview.store.freelist_bytes),
        human_bytes(overview.host_candidate_bytes),
        human_bytes(overview.workspace_payload_bytes),
        if routine.enabled {
            "enabled"
        } else {
            "disabled"
        },
        overview.audit_rows,
        human_bytes(overview.audit_bytes),
        overview.audit_days,
        overview.run_states,
        human_bytes(overview.run_state_bytes),
        overview.runs_days,
        overview.journal_rows,
        human_bytes(overview.journal_bytes),
        overview.journal_days,
        human_bytes(overview.blob_bytes_past_cutoff),
        human_bytes(overview.blob_bytes),
    );
    if overview.store.file_bytes > STORE_WARN_BYTES {
        if routine.enabled {
            return actionable_check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                message,
                "Review all three GC plans before applying; VACUUM only returns free pages, \
                 not retained data."
                    .to_string(),
            );
        }
        let (remediation, call) = store_gc_remediation(runtime.base(), routine.name.as_deref());
        let row = actionable_check(
            CHECK,
            WorkspaceDoctorStatus::Warning,
            message,
            format!(
                "{remediation} Review retention effects first; VACUUM only returns free pages, not retained data."
            ),
        );
        return match call {
            Some(call) => row.with_call(call),
            None => row,
        };
    }
    check(CHECK, WorkspaceDoctorStatus::Ok, message)
}

/// An enabled routine is one whose definition says `enabled: true`. A pause
/// is temporary and does not count as disabled.
fn store_gc_routine(runtime: &Base) -> Result<StoreGcRoutine, OrbitError> {
    let dir = runtime.paths().orbit_dir.join("routines");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StoreGcRoutine {
                enabled: false,
                name: None,
            });
        }
        Err(error) => return Err(OrbitError::Io(error.to_string())),
    };
    let mut found = StoreGcRoutine {
        enabled: false,
        name: None,
    };
    for entry in entries {
        let path = entry
            .map_err(|error| OrbitError::Io(error.to_string()))?
            .path();
        let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
            continue;
        };
        if extension != "yaml" && extension != "yml" {
            continue;
        }
        let raw = fs::read_to_string(&path).map_err(|error| OrbitError::Io(error.to_string()))?;
        let Ok(definition) = parse_routine_yaml(&raw) else {
            continue;
        };
        if definition.target.job_name() != "store_gc_pipeline" {
            continue;
        }
        if definition.enabled {
            found.enabled = true;
            found.name = Some(definition.name);
        } else if found.name.is_none() {
            found.name = Some(definition.name);
        }
    }
    Ok(found)
}

/// The remediation for a disabled store GC routine, and its call when the
/// routine exists: the toggle its text names, bound to the state observed.
fn store_gc_remediation(runtime: &Base, found: Option<&str>) -> (String, Option<RemediationCall>) {
    let name = found.unwrap_or("store-gc");
    let input = serde_json::json!({
        "workspace": runtime.paths().repo_root.display().to_string(),
        "action": "toggle",
        "name": name,
        "expected_enabled": false,
        "enabled": true,
        "target": "job:store_gc_pipeline",
    });
    let command = format!("orbit tool run orbit.routine.control --input '{input}'");
    let remediation = format!(
        "If the plans show this workspace needs regular cleanup, set `enabled: true` in \
         `.orbit/routines/store_gc.yaml` (`{name}`), or run `{command}`."
    );
    let call = found.map(|_| RemediationCall {
        command,
        tool: "orbit.routine.control".to_string(),
        input,
    });
    (remediation, call)
}
