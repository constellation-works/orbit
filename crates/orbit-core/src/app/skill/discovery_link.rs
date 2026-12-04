use orbit_common::OrbitError;
use orbit_common::fs::io::{create_dir_symlink, remove_path_if_exists};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::{default_skill_ids, skill_link_roots};

#[derive(Debug, Clone)]
pub struct LinkResult {
    pub linked_count: usize,
    pub roots: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct UnlinkResult {
    pub removed_count: usize,
    pub cleaned_dirs: Vec<PathBuf>,
}

/// Add or repair links for `skill_ids`, then reap Orbit-owned dangling
/// leftovers whose IDs left the current default set.
pub(crate) fn ensure_skill_links(
    skills_root: &Path,
    skill_ids: &[&str],
    skills_links_dir: &Path,
    force: bool,
) -> Result<bool, OrbitError> {
    if let Some(parent) = skills_links_dir.parent() {
        orbit_common::fs::io::create_private_dir_all(parent).map_err(OrbitError::from)?;
    }

    if let Ok(metadata) = fs::symlink_metadata(skills_links_dir)
        && !metadata.file_type().is_dir()
    {
        if force {
            remove_path_if_exists(skills_links_dir)?;
        } else {
            return Err(OrbitError::InvalidInput(format!(
                "expected '{}' to be a directory for skill links; found non-directory path",
                skills_links_dir.display()
            )));
        }
    }

    if !skills_links_dir.exists() {
        orbit_common::fs::io::create_private_dir_all(skills_links_dir).map_err(OrbitError::from)?;
    } else if !skills_links_dir.is_dir() {
        if force {
            remove_path_if_exists(skills_links_dir)?;
            orbit_common::fs::io::create_private_dir_all(skills_links_dir)
                .map_err(OrbitError::from)?;
        } else {
            return Err(OrbitError::InvalidInput(format!(
                "expected '{}' to be a directory for skill links; found non-directory path",
                skills_links_dir.display()
            )));
        }
    }
    let canonical_skills_root = skills_root.canonicalize().map_err(OrbitError::from)?;

    let mut changed = false;
    for skill_id in skill_ids {
        let target = skills_root.join(skill_id);
        if !target.exists() {
            return Err(OrbitError::InvalidInput(format!(
                "skill target does not exist for link: {}",
                target.display()
            )));
        }
        let link_path = skills_links_dir.join(skill_id);

        if let Ok(link_meta) = fs::symlink_metadata(&link_path) {
            if link_meta.file_type().is_symlink() {
                let resolved_target = resolve_symlink_target(&link_path)?;
                let canonical_expected = canonical_skills_root.join(skill_id);
                if let Ok(canonical_existing) = resolved_target.canonicalize()
                    && canonical_existing == canonical_expected
                {
                    continue;
                }
                fs::remove_file(&link_path).map_err(OrbitError::from)?;
                create_dir_symlink(&target, &link_path)?;
                changed = true;
                continue;
            }
            if force {
                remove_path_if_exists(&link_path)?;
                create_dir_symlink(&target, &link_path)?;
                changed = true;
                continue;
            }
            return Err(OrbitError::InvalidInput(format!(
                "expected '{}' to be a symlink to '{}'; found non-symlink path",
                link_path.display(),
                target.display()
            )));
        }

        create_dir_symlink(&target, &link_path)?;
        changed = true;
    }

    changed |= reap_stale_skill_links(
        skills_root,
        &canonical_skills_root,
        skill_ids,
        skills_links_dir,
    )?;

    Ok(changed)
}

/// Resolve a symlink to the path it names without requiring the target to exist.
fn resolve_symlink_target(link_path: &Path) -> Result<PathBuf, OrbitError> {
    let target_path = fs::read_link(link_path).map_err(OrbitError::from)?;
    if target_path.is_absolute() {
        Ok(target_path)
    } else {
        Ok(link_path
            .parent()
            .unwrap_or(Path::new("."))
            .join(target_path))
    }
}

fn is_orbit_skill_link_target(
    resolved: &Path,
    skills_root: &Path,
    canonical_skills_root: &Path,
    skill_id: &str,
) -> bool {
    resolved == skills_root.join(skill_id) || resolved == canonical_skills_root.join(skill_id)
}

/// Drop client-dir symlinks for skill IDs that left `default_skill_ids()`
/// and whose Orbit-owned target has already been reaped.
///
/// A leftover is removed only when it is a symlink, its name is not a
/// current default, it points at `{skills_root}/{name}` (the path Orbit
/// itself writes), and that target no longer exists. User custom skill
/// directories and custom symlinks that still resolve — or that point
/// outside the Orbit skills root — are left alone.
fn reap_stale_skill_links(
    skills_root: &Path,
    canonical_skills_root: &Path,
    skill_ids: &[&str],
    skills_links_dir: &Path,
) -> Result<bool, OrbitError> {
    if !skills_links_dir.exists() {
        return Ok(false);
    }

    let current: BTreeSet<&str> = skill_ids.iter().copied().collect();
    let mut changed = false;
    let entries = fs::read_dir(skills_links_dir).map_err(OrbitError::from)?;
    for entry in entries {
        let entry = entry.map_err(OrbitError::from)?;
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if current.contains(name.as_str()) {
            continue;
        }
        let meta = fs::symlink_metadata(&path).map_err(OrbitError::from)?;
        if !meta.file_type().is_symlink() {
            continue;
        }
        let resolved = resolve_symlink_target(&path)?;
        if !is_orbit_skill_link_target(&resolved, skills_root, canonical_skills_root, &name) {
            continue;
        }
        if path.exists() {
            continue;
        }
        fs::remove_file(&path).map_err(OrbitError::from)?;
        changed = true;
    }
    Ok(changed)
}

/// Re-create skill symlinks beside the selected global root.
pub(super) fn link_skills(global_root: &Path) -> Result<LinkResult, OrbitError> {
    let skills_root = global_root.join("skills");
    let discovery_roots = skill_link_roots(global_root.parent().unwrap_or(global_root));

    if !skills_root.exists() {
        return Err(OrbitError::InvalidInput(format!(
            "skills root does not exist: {}",
            skills_root.display()
        )));
    }

    let skill_ids = default_skill_ids();
    let mut linked_count = 0usize;
    let mut roots = Vec::new();

    for skills_links_root in &discovery_roots {
        let changed = ensure_skill_links(&skills_root, &skill_ids, skills_links_root, false)?;
        if changed {
            linked_count += skill_ids.len();
        }
        roots.push(skills_links_root.clone());
    }

    Ok(LinkResult {
        linked_count,
        roots,
    })
}

/// Remove shipped core skill symlinks beside the selected global root.
///
/// A symlink is removed only when its name is a current core skill id and its
/// target is the catalog path Orbit writes (`{skills_root}/{id}`, or that
/// path's canonical form). Plugin links, custom links, dangling links that
/// point elsewhere, core-named links that point somewhere else, catalog links
/// under any other name, and ordinary files or directories are left in place.
///
/// A discovery directory is not traversed when it is a symlink, or when the
/// `.agents/` or `.claude/` directory that holds it is one. Following either
/// would delete entries in a directory this root does not own. Removal counts
/// and empty-directory cleanup include only links removed from a real discovery
/// directory.
pub(super) fn unlink_skills(global_root: &Path) -> Result<UnlinkResult, OrbitError> {
    let skills_root = global_root.join("skills");
    let discovery_roots = skill_link_roots(global_root.parent().unwrap_or(global_root));
    let canonical_skills_root = skills_root
        .canonicalize()
        .unwrap_or_else(|_| skills_root.clone());
    let core_ids: BTreeSet<&str> = default_skill_ids().into_iter().collect();
    let mut removed_count = 0usize;
    let mut cleaned_dirs = Vec::new();

    for skills_links_dir in &discovery_roots {
        if !owned_discovery_dir(skills_links_dir)? {
            continue;
        }

        let entries = fs::read_dir(skills_links_dir).map_err(OrbitError::from)?;
        for entry in entries {
            let entry = entry.map_err(OrbitError::from)?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(OrbitError::from)?;
            if !meta.file_type().is_symlink() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if !core_ids.contains(name) {
                continue;
            }
            let resolved = resolve_symlink_target(&path)?;
            if !is_orbit_skill_link_target(&resolved, &skills_root, &canonical_skills_root, name) {
                continue;
            }
            fs::remove_file(&path).map_err(OrbitError::from)?;
            removed_count += 1;
        }

        // Clean up an empty skills dir, then an empty real parent (.agents/ or .claude/).
        // Both checks use symlink metadata so a symlinked directory is never removed.
        if real_empty_dir(skills_links_dir)? {
            fs::remove_dir(skills_links_dir).map_err(OrbitError::from)?;
            cleaned_dirs.push(skills_links_dir.clone());

            if let Some(parent) = skills_links_dir.parent()
                && real_empty_dir(parent)?
            {
                fs::remove_dir(parent).map_err(OrbitError::from)?;
                cleaned_dirs.push(parent.to_path_buf());
            }
        }
    }

    Ok(UnlinkResult {
        removed_count,
        cleaned_dirs,
    })
}

/// Whether `path` is a real directory Orbit may edit.
///
/// A symlink, including one that points at a directory, is not owned: callers
/// must not follow it into another tree. A symlinked parent (`.agents/` or
/// `.claude/`) is not owned either, because `symlink_metadata` on the final
/// component resolves through it. Missing paths are not owned either. A
/// non-directory, non-symlink entry is an error so unlink still fails when the
/// discovery path is a regular file, as `read_dir` did before.
fn owned_discovery_dir(path: &Path) -> Result<bool, OrbitError> {
    if let Some(parent) = path.parent()
        && fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return Ok(false);
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(false),
        Ok(metadata) if metadata.file_type().is_dir() => Ok(true),
        Ok(_) => Err(OrbitError::Io(format!(
            "expected '{}' to be a directory for skill links; found non-directory path",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Whether `path` is a real directory with no entries.
///
/// Symlinks are not empty directories: `read_dir` and `remove_dir` must not
/// follow them into a tree this root does not own.
fn real_empty_dir(path: &Path) -> Result<bool, OrbitError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => dir_is_empty(path),
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn dir_is_empty(path: &Path) -> Result<bool, OrbitError> {
    let mut entries = fs::read_dir(path).map_err(OrbitError::from)?;
    Ok(entries.next().is_none())
}
