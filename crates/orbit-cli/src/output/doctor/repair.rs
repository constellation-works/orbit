use orbit_common::fs::unlocked_path::UNLOCKED_CONTEXT_PATHS_KEY;
use orbit_core::app::doctor::{
    AttemptPinCleanup, OrphanTaskStoreRemoval, Repaired, RetiredConfigKeyRepair,
    WorkspaceDoctorResult, WorkspaceDoctorStatus,
};

/// Report one finished repair on stderr and add its row.
pub(crate) fn push_repaired(
    results: &mut Vec<WorkspaceDoctorResult>,
    repair: Repaired,
    started: std::time::Instant,
) {
    let (check_name, status, message) = match repair {
        Repaired::MissingPrRefs(repaired) => (
            "fix-missing-pr-refs",
            WorkspaceDoctorStatus::Ok,
            format!(
                "Restored pull request references on {} review tasks.",
                repaired.len()
            ),
        ),
        Repaired::StateDirectoryPermissions(repaired) => (
            "fix-state-directory-permissions",
            WorkspaceDoctorStatus::Ok,
            format!(
                "Restricted {repaired} writable Orbit state director{} to owner-only access.",
                if repaired == 1 { "y" } else { "ies" }
            ),
        ),
        Repaired::StaleLocks(cleared) => (
            "fix-stale-locks",
            WorkspaceDoctorStatus::Ok,
            format!("Cleared {cleared} stale lock holder record(s)."),
        ),
        Repaired::StaleTaskLocks(released) => (
            "fix-stale-task-locks",
            WorkspaceDoctorStatus::Ok,
            format!("Released {released} stale task reservation(s)."),
        ),
        Repaired::Graph(removed) => (
            "remove-graph",
            WorkspaceDoctorStatus::Ok,
            format!("Removed {removed} retired graph location(s)."),
        ),
        Repaired::StaleArtifacts(removed) => (
            "fix-stale-artifacts",
            WorkspaceDoctorStatus::Ok,
            format!("Retired {removed} deprecated definition artifact(s)."),
        ),
        Repaired::OrphanTaskStores(removed) => (
            "fix-orphan-task-stores",
            WorkspaceDoctorStatus::Ok,
            orphan_task_store_removal_message(&removed),
        ),
        Repaired::AutomationPins(cleanup) => (
            "fix-automation-pins",
            if cleanup.kept.is_empty()
                && (cleanup.refused.is_none() || cleanup.retained_unproven == 0)
            {
                WorkspaceDoctorStatus::Ok
            } else {
                WorkspaceDoctorStatus::Warning
            },
            automation_pin_cleanup_message(&cleanup),
        ),
        Repaired::RetiredConfigKeys(repair) => (
            "fix-retired-config-keys",
            WorkspaceDoctorStatus::Ok,
            retired_config_key_repair_message(&repair),
        ),
    };
    push_repair_result(results, check_name, started, status, message);
}

fn push_repair_result(
    results: &mut Vec<WorkspaceDoctorResult>,
    check_name: &'static str,
    started: std::time::Instant,
    status: WorkspaceDoctorStatus,
    message: String,
) {
    eprintln!("{message}");
    results.push(WorkspaceDoctorResult {
        call: None,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        check_name: check_name.to_string(),
        status,
        message,
        remediation: None,
    });
}

/// Render `--fix-orphan-task-stores --confirm`'s outcome, naming the empty
/// and populated partition counts separately so a run that deleted task
/// bundles is never described as removing only empty partitions [ORB-12144].
fn orphan_task_store_removal_message(removed: &OrphanTaskStoreRemoval) -> String {
    format!(
        "Removed {} empty orphaned task-store partition(s) and {} populated partition(s) \
         ({} task bundle(s)).",
        removed.empty_partitions, removed.populated_partitions, removed.task_bundles
    )
}

/// Render `--fix-retired-config-keys`: which replacement keys were written,
/// which keys were removed, the backup written beside each edited file, and the
/// task-id floor it saved. An empty repair changed nothing.
fn retired_config_key_repair_message(repair: &RetiredConfigKeyRepair) -> String {
    if repair.removed.is_empty() && repair.written.is_empty() {
        return "No retired, deprecated or unknown config keys were present.".to_string();
    }
    let mut groups: Vec<(String, String, Vec<&str>)> = Vec::new();
    for entry in &repair.removed {
        let config = entry.config_path.display().to_string();
        let backup = entry.backup_path.display().to_string();
        if let Some(group) = groups.iter_mut().find(|group| group.0 == config) {
            group.2.push(entry.key.as_str());
        } else {
            groups.push((config, backup, vec![entry.key.as_str()]));
        }
    }
    let detail = groups
        .iter()
        .map(|(config, backup, keys)| {
            format!("{} from {config} (backup {backup})", keys.join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ");
    let count = repair.removed.len();
    let removed = format!(
        "Removed {count} retired, deprecated or unknown config key{}: {detail}",
        if count == 1 { "" } else { "s" }
    );
    let written = repair
        .written
        .iter()
        .map(|entry| format!("{} in {}", entry.key, entry.config_path.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let message = match (count, written.is_empty()) {
        (_, true) => format!("{removed}."),
        (0, false) => format!("Rewrote deprecated config values: {written}."),
        (_, false) => format!("{removed}; wrote their replacements first: {written}."),
    };
    let moved_paths = repair
        .written
        .iter()
        .any(|entry| entry.key == UNLOCKED_CONTEXT_PATHS_KEY);
    let message = if moved_paths {
        format!("{message} An entry there frees a whole folder only when written as `folder/**`.")
    } else {
        message
    };
    match repair.task_id_floor {
        Some(floor) if floor.changed => format!(
            "{message} Saved the task-id floor first: the next number is {}.",
            floor.next
        ),
        Some(floor) => format!(
            "{message} The task registry had already passed the task-id floor: the next number \
             stays {}.",
            floor.next
        ),
        None => message,
    }
}

/// Render `--fix-automation-pins`'s outcome: what it reclaimed, why the rest
/// of its own namespace stayed, and every pin it retained without proof of
/// ownership.
fn automation_pin_cleanup_message(cleanup: &AttemptPinCleanup) -> String {
    let mut message = match &cleanup.refused {
        Some(reason) => format!(
            "Reclaimed no automation attempt pins: ownership of {} is not proved ({reason}); \
             retained {} owned pin(s).",
            cleanup.namespace, cleanup.retained_unproven,
        ),
        None => format!(
            "Reclaimed {} unreferenced automation attempt pin(s) under {}; kept {} in flight, \
             {} live-run.",
            cleanup.released.len(),
            cleanup.namespace,
            cleanup.retained_active,
            cleanup.retained_live_run,
        ),
    };
    message.push_str(&format!(
        " Retained {} legacy shared pin(s) under refs/orbit/automation/ with no recorded owner \
         and {} pin namespace(s) owned by other Orbit roots or workspaces.",
        cleanup.retained_legacy, cleanup.foreign_owners,
    ));
    if !cleanup.kept.is_empty() {
        message.push_str(&format!(
            " Could not delete (moved or locked): {}.",
            cleanup.kept.join(", ")
        ));
    }
    if !cleanup.unrecognized.is_empty() {
        message.push_str(&format!(
            " Left unrecognized refs untouched: {}.",
            cleanup.unrecognized.join(", ")
        ));
    }
    message
}
