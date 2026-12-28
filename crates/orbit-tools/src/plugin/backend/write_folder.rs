//! The write folders of one backend start.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::Component;

use super::*;

/// How many symbolic links one entry may pass through: the bound Linux sets on
/// one path lookup.
const MAX_LINK_HOPS: usize = 40;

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
/// cannot be resolved), and one that passes through more than
/// [`MAX_LINK_HOPS`] links.
///
/// Each entry in `writable_trees` must already be resolved with
/// [`physical_with_missing_tail`], matching `granted`. Walking `requested`
/// component by component with `symlink_metadata`, and continuing with the
/// components of each link's target, puts the same question to every link on
/// the way: however the path entered a writable tree, and also when it enters
/// and leaves one behind a link made outside every tree. Such a link is
/// otherwise left alone.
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
    let holding_tree = |folder: &Path| writable_trees.iter().find(|tree| folder.starts_with(tree));
    let mut resolved = PathBuf::new();
    let mut missing: Vec<OsString> = Vec::new();
    // What is still to be walked from `resolved`.
    let mut rest = absolute;
    let mut hops = 0;
    'walk: loop {
        let mut components = rest.components();
        while let Some(component) = components.next() {
            let name = match component {
                Component::Prefix(_) | Component::RootDir => {
                    resolved.push(component.as_os_str());
                    continue;
                }
                Component::CurDir => continue,
                Component::ParentDir => {
                    if missing.pop().is_none() {
                        resolved.pop();
                    }
                    continue;
                }
                Component::Normal(name) => name,
            };
            if !missing.is_empty() {
                missing.push(name.to_os_string());
                continue;
            }
            let candidate = resolved.join(name);
            let uninspected = |error: std::io::Error| {
                holding_tree(&resolved).map(|tree| {
                    PluginManifestError::new(
                        field,
                        format!(
                            "'{declared}' cannot inspect `{}` inside `{}`: {error}",
                            candidate.display(),
                            tree.display(),
                        ),
                    )
                })
            };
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
                    hops += 1;
                    if hops > MAX_LINK_HOPS {
                        return Err(PluginManifestError::new(
                            field,
                            format!(
                                "'{declared}' passes through more than {MAX_LINK_HOPS} symbolic \
                                 links, as a loop of links does; plugin filesystem grants must \
                                 name a path that ends"
                            ),
                        ));
                    }
                    match std::fs::read_link(&candidate) {
                        Ok(target) => {
                            rest = target.join(components.as_path());
                            continue 'walk;
                        }
                        Err(error) => {
                            if let Some(refusal) = uninspected(error) {
                                return Err(refusal);
                            }
                            missing.push(name.to_os_string());
                        }
                    }
                }
                Ok(_) => match candidate.canonicalize() {
                    Ok(target) => resolved = target,
                    Err(error) => {
                        if let Some(refusal) = uninspected(error) {
                            return Err(refusal);
                        }
                        missing.push(name.to_os_string());
                    }
                },
                Err(error)
                    if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
                {
                    missing.push(name.to_os_string());
                }
                Err(error) => {
                    if let Some(refusal) = uninspected(error) {
                        return Err(refusal);
                    }
                    missing.push(name.to_os_string());
                }
            }
        }
        return Ok(());
    }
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
