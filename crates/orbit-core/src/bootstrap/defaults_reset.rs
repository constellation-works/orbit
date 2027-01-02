//! Which paths `orbit init --force` replaces or retires in a global root.
//!
//! The plan names only paths Orbit owns: the staged shipped defaults, files the
//! managed-asset manifests record as shipped by an earlier release, and the
//! retired provider executors. Every other file under the default directories
//! belongs to the operator, so the swap never moves it.

use orbit_common::OrbitError;
use orbit_common::fs::io::create_private_dir_all;
use orbit_common::security::release::sha256_hex;
use orbit_types::workflow::activity_job::RETIRED_PROVIDER_IDS;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::unit::managed_asset::{
    ConfinedAssetPath, MANAGED_ASSET_MANIFEST_FILE, ManagedAssetLayout, free_preservation_path,
    load_managed_asset_manifest, resolve_confined_asset_path,
};

/// Paths relative to the global root, in the order the swap visits them.
#[derive(Debug, Default)]
pub(super) struct ResetPlan {
    /// Staged paths to install, replacing whatever is live there.
    pub(super) install: Vec<PathBuf>,
    /// Live paths to take out without a replacement.
    pub(super) remove: Vec<PathBuf>,
    pub(super) retired_activities: usize,
    pub(super) retired_jobs: usize,
    pub(super) warnings: Vec<String>,
}

/// Plan the reset of `orbit_root` to the defaults seeded under `stage_root`.
///
/// Changes nothing in `orbit_root`. A modified retired file is copied to its
/// preservation path under `stage_root`, so the swap installs the copy and
/// removes the original together.
pub(super) fn plan_defaults_reset(
    orbit_root: &Path,
    stage_root: &Path,
) -> Result<ResetPlan, OrbitError> {
    let mut plan = ResetPlan::default();
    for (dir, asset_kind, layout) in [
        ("skills", "skill", ManagedAssetLayout::RelativePath),
        (
            "resources/activities",
            "activity",
            ManagedAssetLayout::YamlStem,
        ),
        ("resources/jobs", "job", ManagedAssetLayout::YamlStem),
    ] {
        let retired = plan_retired_assets(
            orbit_root,
            stage_root,
            Path::new(dir),
            asset_kind,
            layout,
            &mut plan,
        )?;
        match asset_kind {
            "activity" => plan.retired_activities = retired,
            "job" => plan.retired_jobs = retired,
            _ => {}
        }
    }
    // Installs first: they refuse a file or directory mismatch on a shipped
    // path (such as `resources/executors`) before the retired-executor probe
    // can fail on it with an unrelated `ENOTDIR`.
    plan_installs(orbit_root, stage_root, Path::new(""), &mut plan.install)?;
    plan_retired_executors(orbit_root, &mut plan.remove)?;
    // Provenance records and the defaults stamp land after the files they
    // describe.
    plan.install.sort_by_key(|path| {
        path.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(".orbit-"))
    });
    Ok(plan)
}

/// Plan the removal of the retired provider executors. Executors have no
/// manifest, and seeding always drops these removed provider lanes, so a reset
/// does too. A directory at one of their paths is the operator's, so it refuses
/// the reset.
fn plan_retired_executors(orbit_root: &Path, remove: &mut Vec<PathBuf>) -> Result<(), OrbitError> {
    for retired in RETIRED_PROVIDER_IDS {
        let relative = PathBuf::from(format!("resources/executors/{retired}.yaml"));
        let live = orbit_root.join(&relative);
        match fs::symlink_metadata(&live) {
            Ok(metadata) if metadata.is_dir() => {
                return Err(OrbitError::InvalidInput(format!(
                    "cannot reset defaults: '{}' is a directory where Orbit removes a retired executor file; move it aside, then rerun `orbit init --force`. Nothing was modified",
                    live.display()
                )));
            }
            Ok(_) => remove.push(relative),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(OrbitError::io_with_context(
                    &error,
                    format!(
                        "cannot reset defaults: inspect '{}': {error}",
                        live.display()
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Plan the removal of every file `dir`'s live manifest records but this
/// binary no longer ships. Returns how many are retired.
fn plan_retired_assets(
    orbit_root: &Path,
    stage_root: &Path,
    dir: &Path,
    asset_kind: &str,
    layout: ManagedAssetLayout,
    plan: &mut ResetPlan,
) -> Result<usize, OrbitError> {
    let live_dir = orbit_root.join(dir);
    let manifest_path = live_dir.join(MANAGED_ASSET_MANIFEST_FILE);
    let recorded = match load_managed_asset_manifest(&manifest_path, asset_kind, layout) {
        Ok(Some(manifest)) => manifest.assets,
        Ok(None) => return Ok(0),
        Err(error) => {
            plan.warnings.push(format!(
                "kept every {asset_kind} file this release does not ship, because the record of earlier shipped files could not be read: {error}"
            ));
            return Ok(0);
        }
    };

    let mut retired = 0;
    for (name, managed_digest) in &recorded {
        let asset = layout.relative_path(name);
        let relative = dir.join(&asset);
        if fs::symlink_metadata(stage_root.join(&relative)).is_ok() {
            continue;
        }
        let live = match resolve_confined_asset_path(&live_dir, &asset)? {
            ConfinedAssetPath::File(path) => path,
            ConfinedAssetPath::Missing => continue,
            ConfinedAssetPath::Unsafe(component) => {
                plan.warnings.push(format!(
                    "retired managed {asset_kind} `{name}` was left in place because '{}' is linked or is not the expected file or directory type",
                    component.display()
                ));
                continue;
            }
        };
        let content = fs::read(&live).map_err(|error| {
            OrbitError::io_with_context(
                &error,
                format!(
                    "read retired managed {asset_kind} '{}': {error}",
                    live.display()
                ),
            )
        })?;
        if sha256_hex(&content) != *managed_digest {
            let preserved = free_preservation_path(&live_dir, asset_kind, layout, name)?;
            stage_preserved_copy(orbit_root, stage_root, &live, &preserved)?;
            plan.warnings.push(format!(
                "retired managed {asset_kind} `{name}` was locally modified; Orbit removed it from the active catalog and preserved it at '{}'. Review that file, then migrate it under a new user-authored name or delete it",
                preserved.display()
            ));
        }
        plan.remove.push(relative);
        retired += 1;
    }
    Ok(retired)
}

fn stage_preserved_copy(
    orbit_root: &Path,
    stage_root: &Path,
    source: &Path,
    preserved: &Path,
) -> Result<(), OrbitError> {
    let relative = preserved.strip_prefix(orbit_root).map_err(|_| {
        OrbitError::InvalidInput(format!(
            "preservation path '{}' is outside '{}'",
            preserved.display(),
            orbit_root.display()
        ))
    })?;
    let staged = stage_root.join(relative);
    if let Some(parent) = staged.parent() {
        create_private_dir_all(parent).map_err(OrbitError::from)?;
    }
    fs::copy(source, &staged).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!("stage a copy of '{}': {error}", source.display()),
        )
    })?;
    Ok(())
}

/// Collect the staged paths to install beneath `relative`.
///
/// A directory that exists on both sides is descended into, which leaves live
/// entries Orbit does not ship untouched. A directory missing from the live
/// root is installed whole. A live symlink at a shipped path is replaced,
/// never followed.
fn plan_installs(
    orbit_root: &Path,
    stage_root: &Path,
    relative: &Path,
    install: &mut Vec<PathBuf>,
) -> Result<(), OrbitError> {
    let staged_dir = stage_root.join(relative);
    let read_error = |error: std::io::Error| {
        OrbitError::io_with_context(
            &error,
            format!("read staged defaults '{}': {error}", staged_dir.display()),
        )
    };
    let names = fs::read_dir(&staged_dir)
        .map_err(read_error)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(read_error)?;
    for name in names {
        let path = relative.join(name);
        let staged_is_dir = stage_root.join(&path).is_dir();
        let live = orbit_root.join(&path);
        let live_type = match fs::symlink_metadata(&live) {
            Ok(metadata) => Some(metadata.file_type()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(OrbitError::io_with_context(
                    &error,
                    format!(
                        "cannot reset defaults: inspect '{}': {error}",
                        live.display()
                    ),
                ));
            }
        };
        match live_type {
            Some(live_type) if !live_type.is_symlink() && live_type.is_dir() != staged_is_dir => {
                let (found, shipped) = if staged_is_dir {
                    ("a file", "directory")
                } else {
                    ("a directory", "file")
                };
                return Err(OrbitError::InvalidInput(format!(
                    "cannot reset defaults: '{}' is {found} where Orbit ships a {shipped}; move it aside, then rerun `orbit init --force`. Nothing was modified",
                    live.display()
                )));
            }
            Some(live_type) if live_type.is_dir() => {
                plan_installs(orbit_root, stage_root, &path, install)?;
            }
            _ => install.push(path),
        }
    }
    Ok(())
}
