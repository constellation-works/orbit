//! The write folders of one backend start.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::Component;

use super::*;

/// One granted write folder: the path the grant names, and the folder it led
/// to when it was checked. Every check reads that one result and the sandbox
/// rule is written from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriteFolder {
    pub(crate) requested: PathBuf,
    /// For a folder that did not exist yet, its existing ancestors resolved
    /// and the missing names behind them.
    pub(crate) granted: PathBuf,
}

impl WriteFolder {
    /// Refuse the start when the path leads somewhere else than when it was
    /// checked.
    pub(super) fn refuse_moved(&self) -> Result<(), OrbitError> {
        let now = physical_with_missing_tail(&self.requested);
        if now == self.granted {
            return Ok(());
        }
        Err(moved("write", &self.requested, &now, &self.granted))
    }
}

/// Refuse an `fs.write` or `fs.read` entry whose resolution traverses a
/// symbolic link inside one of `writable_trees` and leaves that tree (or
/// cannot be resolved).
///
/// Each entry in `writable_trees` must already be resolved with
/// [`physical_with_missing_tail`], matching `granted`. Walking `requested`
/// component by component with `symlink_metadata` catches links regardless of
/// how the path entered the writable tree — including via `..` from a sibling
/// or via the physical spelling of a tree behind an ancestor alias — while
/// leaving operator-made links outside those trees untouched.
pub(super) fn refuse_writable_tree_symlink_escape(
    field: &str,
    declared: &str,
    requested: &Path,
    granted: &Path,
    writable_trees: &[PathBuf],
) -> Result<(), PluginManifestError> {
    if writable_trees.is_empty() {
        return Ok(());
    }
    let absolute = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(requested),
            Err(error) => {
                return Err(PluginManifestError::new(
                    field,
                    format!("'{declared}' cannot be resolved from the current directory: {error}"),
                ));
            }
        }
    };
    let mut resolved = PathBuf::new();
    let mut missing: Vec<OsString> = Vec::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if missing.pop().is_none() {
                    resolved.pop();
                }
            }
            Component::Normal(name) => {
                if !missing.is_empty() {
                    missing.push(name.to_os_string());
                    continue;
                }
                let candidate = resolved.join(name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        let canonical = candidate.canonicalize();
                        let escaped_tree = writable_trees.iter().find(|tree| {
                            resolved.starts_with(tree)
                                && match &canonical {
                                    Ok(target) => {
                                        !target.starts_with(tree) || !granted.starts_with(tree)
                                    }
                                    Err(_) => true,
                                }
                        });
                        if let Some(tree) = escaped_tree {
                            return Err(match canonical {
                                Ok(_) => PluginManifestError::new(
                                    field,
                                    format!(
                                        "'{declared}' resolves through a symbolic link to `{}` \
                                         outside `{}`; plugin filesystem grants may not follow \
                                         symbolic links out of a plugin-writable directory",
                                        granted.display(),
                                        tree.display(),
                                    ),
                                ),
                                Err(_) => PluginManifestError::new(
                                    field,
                                    format!(
                                        "'{declared}' resolves through an unresolvable symbolic \
                                         link `{}` inside `{}`; plugin filesystem grants may not \
                                         follow symbolic links out of a plugin-writable directory",
                                        candidate.display(),
                                        tree.display(),
                                    ),
                                ),
                            });
                        }
                        match canonical {
                            Ok(target) => resolved = target,
                            Err(_) => missing.push(name.to_os_string()),
                        }
                    }
                    Ok(_) => match candidate.canonicalize() {
                        Ok(target) => resolved = target,
                        Err(_) => missing.push(name.to_os_string()),
                    },
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::NotFound | ErrorKind::NotADirectory
                        ) =>
                    {
                        missing.push(name.to_os_string());
                    }
                    Err(error) => {
                        if let Some(tree) = writable_trees
                            .iter()
                            .find(|tree| resolved.starts_with(tree))
                        {
                            return Err(PluginManifestError::new(
                                field,
                                format!(
                                    "'{declared}' cannot inspect `{}` inside `{}`: {error}",
                                    candidate.display(),
                                    tree.display(),
                                ),
                            ));
                        }
                        missing.push(name.to_os_string());
                    }
                }
            }
        }
    }
    Ok(())
}

/// `requested` led to `granted` when it was checked, and leads to `now`.
pub(super) fn moved(kind: &str, requested: &Path, now: &Path, granted: &Path) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "spec.permissions.fs.{kind}: `{}` now resolves to `{}` rather than the granted `{}`; the \
         plugin was not started. Start it again to have the new path checked",
        requested.display(),
        now.display(),
        granted.display()
    ))
}
