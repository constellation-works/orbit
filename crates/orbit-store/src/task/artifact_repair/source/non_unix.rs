//! Recovery source traversal on non-Unix hosts.

// Always compiled as a module so Linux Rust extraction sees this file; its
// items remain gated to non-Unix targets.

#[cfg(not(unix))]
mod imp {
    use orbit_common::OrbitError;
    use orbit_common::fs::io::apply_no_follow_flags;
    use std::fs::{self, OpenOptions};
    use std::io::Read;
    use std::path::{Component, Path, PathBuf};

    use crate::task::artifact_repair::source::OpenedSource;

    pub(super) fn validate_source_paths(
        paths: &[PathBuf],
    ) -> Result<Vec<OpenedSource>, OrbitError> {
        let mut validated = Vec::with_capacity(paths.len());
        for raw in paths {
            let canonical = reject_symlink_ancestors_for_source(raw)?;
            let meta = fs::symlink_metadata(&canonical).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    OrbitError::InvalidInput(format!(
                        "source path '{}' does not exist",
                        raw.display()
                    ))
                } else {
                    OrbitError::Io(format!("inspect source path '{}': {err}", raw.display()))
                }
            })?;
            if meta.file_type().is_symlink() {
                return Err(OrbitError::InvalidInput(format!(
                    "source path '{}' must not be a symbolic link",
                    raw.display()
                )));
            }
            if meta.is_file() {
                validated.push(OpenedSource::File {
                    display_path: raw.display().to_string(),
                    canonical_path: canonical,
                });
            } else if meta.is_dir() {
                let mut files = Vec::new();
                collect_contained_source_dir_files(&canonical, &canonical, &mut files)?;
                files.sort_by(|left, right| left.1.cmp(&right.1));
                validated.push(OpenedSource::Directory { files });
            } else {
                return Err(OrbitError::InvalidInput(format!(
                    "source path '{}' must be a regular file or directory",
                    raw.display()
                )));
            }
        }
        Ok(validated)
    }

    fn reject_symlink_ancestors_for_source(raw: &Path) -> Result<PathBuf, OrbitError> {
        if raw.as_os_str().is_empty() {
            return Err(OrbitError::InvalidInput(
                "source path must not be empty".to_string(),
            ));
        }
        let full = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|err| OrbitError::Io(format!("resolve current directory: {err}")))?
                .join(raw)
        };
        let mut current = PathBuf::new();
        for component in full.components() {
            match component {
                Component::Prefix(prefix) => current.push(prefix.as_os_str()),
                Component::RootDir => current.push(component.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !current.pop() {
                        return Err(OrbitError::InvalidInput(format!(
                            "source path '{}' escapes filesystem root",
                            raw.display()
                        )));
                    }
                }
                Component::Normal(segment) => {
                    current.push(segment);
                    let meta = fs::symlink_metadata(&current).map_err(|err| {
                        if err.kind() == std::io::ErrorKind::NotFound {
                            OrbitError::InvalidInput(format!(
                                "source path '{}' does not exist",
                                raw.display()
                            ))
                        } else {
                            OrbitError::Io(format!(
                                "inspect source path '{}': {err}",
                                current.display()
                            ))
                        }
                    })?;
                    if meta.file_type().is_symlink() {
                        return Err(OrbitError::InvalidInput(format!(
                            "source path '{}' traverses symbolic link '{}'",
                            raw.display(),
                            current.display()
                        )));
                    }
                }
            }
        }
        fs::canonicalize(&current).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                OrbitError::InvalidInput(format!("source path '{}' does not exist", raw.display()))
            } else {
                OrbitError::Io(format!(
                    "canonicalize source path '{}': {err}",
                    raw.display()
                ))
            }
        })
    }

    fn collect_contained_source_dir_files(
        canonical_root: &Path,
        dir: &Path,
        out: &mut Vec<(String, PathBuf, u64)>,
    ) -> Result<(), OrbitError> {
        let entries = fs::read_dir(dir).map_err(|err| {
            OrbitError::Io(format!("read source directory '{}': {err}", dir.display()))
        })?;
        for entry in entries {
            let entry = entry.map_err(|err| {
                OrbitError::Io(format!(
                    "read entry in source directory '{}': {err}",
                    dir.display()
                ))
            })?;
            let child = entry.path();
            let meta = fs::symlink_metadata(&child).map_err(|err| {
                OrbitError::Io(format!("inspect source entry '{}': {err}", child.display()))
            })?;
            if meta.file_type().is_symlink() {
                return Err(OrbitError::InvalidInput(format!(
                    "source directory '{}' contains symbolic link '{}'",
                    canonical_root.display(),
                    child.display()
                )));
            }
            let canonical_child = fs::canonicalize(&child).map_err(|err| {
                OrbitError::Io(format!(
                    "canonicalize source entry '{}': {err}",
                    child.display()
                ))
            })?;
            if !canonical_child.starts_with(canonical_root) {
                return Err(OrbitError::InvalidInput(format!(
                    "source entry '{}' escapes source directory '{}'",
                    child.display(),
                    canonical_root.display()
                )));
            }
            if meta.is_dir() {
                collect_contained_source_dir_files(canonical_root, &canonical_child, out)?;
            } else if meta.is_file() {
                out.push((
                    canonical_child.display().to_string(),
                    canonical_child,
                    meta.len(),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn read_source_file_no_follow(path: &Path) -> Result<Vec<u8>, OrbitError> {
        let mut options = OpenOptions::new();
        options.read(true);
        apply_no_follow_flags(&mut options);
        let mut file = options.open(path).map_err(|err| {
            OrbitError::Io(format!("open source file '{}': {err}", path.display()))
        })?;
        let meta = file.metadata().map_err(|err| {
            OrbitError::Io(format!("stat source file '{}': {err}", path.display()))
        })?;
        if !meta.is_file() {
            return Err(OrbitError::InvalidInput(format!(
                "source path '{}' must be a regular file",
                path.display()
            )));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|err| {
            OrbitError::Io(format!("read source file '{}': {err}", path.display()))
        })?;
        Ok(bytes)
    }
}

#[cfg(not(unix))]
pub(super) use imp::{read_source_file_no_follow, validate_source_paths};
