use orbit_common::OrbitError;
use std::path::{Path, PathBuf};

/// The client skill-discovery directories under `base_root`.
pub(crate) fn skill_link_roots(base_root: &Path) -> Vec<PathBuf> {
    [".agents", ".claude"]
        .into_iter()
        .map(|dir| base_root.join(dir).join("skills"))
        .collect()
}

pub(crate) fn skill_link_remediation(path: &Path) -> String {
    format!(
        "Restore the skill target or manually remove the dangling symlink at `{}`.",
        path.display(),
    )
}

/// Inspect only immediate symlinks, without modifying discovery entries or targets.
pub(crate) fn dangling_client_skill_links(
    skills_links_dirs: &[PathBuf],
) -> Result<Vec<PathBuf>, OrbitError> {
    let mut links = Vec::new();
    for dir in skills_links_dirs {
        if !dir.exists() {
            continue;
        }
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(dir).map_err(|e| OrbitError::Io(e.to_string()))? {
            paths.push(entry.map_err(|e| OrbitError::Io(e.to_string()))?.path());
        }
        paths.sort();
        for path in paths {
            let meta =
                std::fs::symlink_metadata(&path).map_err(|e| OrbitError::Io(e.to_string()))?;
            if !meta.file_type().is_symlink() {
                continue;
            }
            if path.exists() {
                continue;
            }
            links.push(path);
        }
    }
    Ok(links)
}
