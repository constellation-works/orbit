//! Findings for definition-artifact health.

use orbit_automation::auto_tasks::settings::{AutoTaskOverrides, AutoTaskSettings};
use orbit_common::protocol::yaml::parse_auto_task_yaml;
use std::path::{Path, PathBuf};

use super::health::{
    ArtifactCondition, ArtifactFinding, ArtifactKind, ArtifactProvenance, ManagedCatalog,
    init_command, provenance,
};
use crate::app::auto_task::{
    StaleAutoTaskContract, bundled_run_failure_definition, classify_bundled_file,
    stale_run_failure_contract,
};

pub(super) fn auto_task_fork_finding(
    name: &str,
    path: PathBuf,
    tracked: bool,
    overrides: &AutoTaskOverrides,
    stale_shipped_body: bool,
) -> ArtifactFinding {
    let kind = ArtifactKind::AutoTask;
    let provenance = if tracked {
        ArtifactProvenance::LocallyModified
    } else {
        ArtifactProvenance::UserAuthored
    };
    let settings = overrides.settings.field_names();
    let settings_clause = if settings.is_empty() {
        String::new()
    } else {
        format!("; operator settings: {}", settings.join(", "))
    };
    if overrides.body_fields.is_empty() {
        return ArtifactFinding {
            kind,
            name: name.to_string(),
            path,
            condition: ArtifactCondition::Stale,
            provenance,
            detail: if stale_shipped_body {
                format!("`{name}` has a stale shipped body (will upgrade on sync){settings_clause}")
            } else {
                format!(
                    "`{name}` differs from its bundled default only in settings{settings_clause}, \
                     so Orbit stopped refreshing its body"
                )
            },
            remediation: format!(
                "Run `{}` to move the settings into the auto-task settings table and manage the bundled body again.",
                init_command(kind)
            ),
        };
    }
    ArtifactFinding {
        kind,
        name: name.to_string(),
        path,
        condition: ArtifactCondition::Forked,
        provenance,
        detail: format!(
            "`{name}` is a body fork of its bundled default; body fields: {}{settings_clause}. \
             Orbit preserves it and no longer applies upstream template changes to it",
            overrides.body_fields.join(", ")
        ),
        remediation: format!(
            "Keep the fork to retain its body edits, or set those body fields back to the bundled values with `orbit auto-task update {name}` and run `{}` to manage the body again; its settings are kept.",
            init_command(kind)
        ),
    }
}

/// Diagnose a kept demoted default's copy against its bundled reference body.
///
/// Sync never upgrades a kept copy, so an older shipped body and a settings-only
/// edit are not reported: no sync can act on either. A body fork is kept as
/// authored and its remedy is an explicit edit. A stale host-aware deduplication
/// contract is reported with its adopt remedy. An unparsable copy is a load
/// fault the auto-task loader reports, not a finding here.
pub(super) fn kept_reference_finding(
    name: &str,
    path: PathBuf,
    rendered: &str,
    on_disk: &str,
    tracked: Option<&String>,
    settings: Option<&AutoTaskSettings>,
    base_branch: &str,
) -> Option<ArtifactFinding> {
    let kind = ArtifactKind::AutoTask;
    let fork = classify_bundled_file(rendered, on_disk, tracked, settings, base_branch)
        .ok()
        .flatten()
        .map(|classified| classified.overrides)
        .filter(|overrides| !overrides.body_fields.is_empty());
    let stale = parse_auto_task_yaml(on_disk).ok().and_then(|effective| {
        bundled_run_failure_definition(base_branch)
            .and_then(|bundled| stale_run_failure_contract(&effective, &bundled))
    });
    let origin = provenance(kind, name, tracked, on_disk);
    match (fork, stale) {
        (Some(overrides), stale) => {
            let settings_fields = overrides.settings.field_names();
            let settings_clause = if settings_fields.is_empty() {
                String::new()
            } else {
                format!("; operator settings: {}", settings_fields.join(", "))
            };
            let mut detail = format!(
                "`{name}` is a body fork of its bundled default; body fields: {}{settings_clause}. \
                 Orbit preserves it and no longer applies upstream template changes to it",
                overrides.body_fields.join(", ")
            );
            let mut remediation = format!(
                "Keep the fork to retain its body edits, or set those body fields back to the bundled values with `orbit auto-task update {name}`; its settings are kept."
            );
            if let Some(stale) = stale {
                detail = format!("{detail}. {}", stale_contract_clause(&stale));
                remediation = stale.remediation;
            }
            Some(ArtifactFinding {
                kind,
                name: name.to_string(),
                path,
                condition: ArtifactCondition::Forked,
                provenance: origin,
                detail,
                remediation,
            })
        }
        (None, Some(stale)) => Some(ArtifactFinding {
            kind,
            name: name.to_string(),
            path,
            condition: ArtifactCondition::Stale,
            provenance: origin,
            detail: format!(
                "`{name}` is a workspace-local definition. {}",
                stale_contract_clause(&stale)
            ),
            remediation: stale.remediation,
        }),
        (None, None) => None,
    }
}

pub(super) fn stale_contract_clause(stale: &StaleAutoTaskContract) -> String {
    format!(
        "Stale contract: this body omits {} (missing: {}); a scan minted from it would \
         undercount host-distinct follower failures.",
        stale.contract,
        stale.missing.join(", ")
    )
}

/// Whether `path` is the managed catalog file for `name`.
///
/// A directory walk that canonicalizes its root (auto-tasks) still matches.
/// Only parent directories are canonicalized, so a symlink file in another
/// catalog cannot borrow this location by pointing at the managed bytes.
pub(super) fn is_managed_artifact_location(
    catalog: &ManagedCatalog,
    name: &str,
    path: &Path,
) -> bool {
    same_catalog_file(&catalog.path_of(name), path)
}

pub(super) fn same_catalog_file(managed: &Path, path: &Path) -> bool {
    if managed == path {
        return true;
    }
    let (Some(managed_name), Some(path_name)) = (managed.file_name(), path.file_name()) else {
        return false;
    };
    if managed_name != path_name {
        return false;
    }
    let (Some(managed_dir), Some(path_dir)) = (managed.parent(), path.parent()) else {
        return false;
    };
    managed_dir == path_dir
        || matches!(
            (
                std::fs::canonicalize(managed_dir),
                std::fs::canonicalize(path_dir)
            ),
            (Ok(managed_dir), Ok(path_dir)) if managed_dir == path_dir
        )
}

/// The catalog entry dispatch actually loads: a YAML stem, or a skill's
/// `SKILL.md`. Reference files under a skill tree are not independent
/// definitions, so a missing one is not reported here.
pub(super) fn is_primary_shipped_asset(kind: ArtifactKind, name: &str) -> bool {
    match kind {
        ArtifactKind::Skill => Path::new(name)
            .file_name()
            .is_some_and(|file_name| file_name == "SKILL.md"),
        ArtifactKind::Job
        | ArtifactKind::Activity
        | ArtifactKind::AutoTask
        | ArtifactKind::Routine => true,
    }
}
