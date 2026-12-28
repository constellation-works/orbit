//! Physical identity of a path whose tail may not exist yet.
//!
//! Every variant here answers the same question — where on disk does this
//! path land — by resolving the part that exists through the kernel and
//! re-appending the names that do not. Each answer feeds a containment
//! decision, and the variants differ exactly where those decisions differ, so
//! pick one by its contract rather than by which crate a caller already
//! imports:
//!
//! - [`physical_with_missing_tail`] — per-component canonicalization that
//!   applies `..` where the kernel would; infallible. Use when the answer is
//!   compared against roots resolved the same way (sandbox write grants).
//! - [`lexical_normalize`] — collapses `.` and `..` by name alone, never
//!   touching the filesystem. Use for comparisons that must not depend on what
//!   exists on this host.
//! - [`resolve_symlinks`] — follows *dangling* symlinks to their targets,
//!   bounded by the kernel's `ELOOP` limit, and fails closed. Use when a write
//!   through a dangling link would land at its target (policy rule matching,
//!   artifact source confinement).
//! - [`canonicalize_existing_prefix_checked`] — canonicalizes the deepest
//!   existing ancestor, surfaces any error other than `NotFound`, and answers
//!   `None` when it runs out of ancestors. Use when the caller must reject an
//!   unreadable or unresolvable path itself (Linux sandbox runtime paths).
//! - [`canonicalize_existing_prefix`] — the lenient walk: moves past
//!   per-component errors (such as a regular file or unreadable directory
//!   ancestor), follows symlinks including dangling ones bounded by
//!   `MAX_SYMLINK_FOLLOWS`, and returns the input unchanged when no ancestor
//!   canonicalizes or the symlink bound is exceeded. Use for best-effort
//!   anchoring that a later check still bounds (task selector anchors).
//!
//! Parent components (`..`) and dangling symlinks in the missing part of a
//! path are handled differently by each variant:
//!
//! | Variant | `..` in the missing tail | Dangling symlink |
//! | --- | --- | --- |
//! | [`physical_with_missing_tail`] | applied: cancels the missing name before it, else climbs the resolved prefix | not followed; a missing name |
//! | [`lexical_normalize`] | applied by name alone | not followed; the filesystem is never read |
//! | [`resolve_symlinks`] | cancels, re-resolves | followed (`ELOOP`), fails closed |
//! | [`canonicalize_existing_prefix_checked`] | never applied: the walk answers `Ok(None)` on reaching one | not followed; a missing name |
//! | [`canonicalize_existing_prefix`] | cancels, re-resolves | followed (`ELOOP`), fallback |
//!
//! A `..` that follows an existing component is resolved by the kernel during
//! canonicalization in every filesystem-reading variant. In
//! [`resolve_symlinks`] and [`canonicalize_existing_prefix`], `..` cancels a
//! missing name before it (or climbs the canonical prefix) and re-resolves
//! subsequent existing components and symlinks; both follow dangling links,
//! bounded by `MAX_SYMLINK_FOLLOWS` (failing closed vs falling back to input).

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::OrbitError;

/// Cap on symlink traversals while resolving a not-yet-existing tail. Mirrors
/// the kernel's `ELOOP` limit; a cycle of dangling links fails closed here
/// instead of looping.
const MAX_SYMLINK_FOLLOWS: usize = 40;

enum PendingComponent {
    Normal(OsString),
    ParentDir,
    Prefix(OsString),
    RootDir,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResolutionMode {
    /// Treat per-component errors (such as unreadable directories) as
    /// unresolved tail names so higher ancestors still canonicalize.
    Lenient,
    /// Fail closed on unexpected filesystem errors (anything other than
    /// `NotFound` or `NotADirectory`) and on symlink-loop exhaustion.
    Strict,
}

/// The path as the kernel resolves it, for a path that need not exist.
///
/// Components are resolved left to right. Every component that exists is
/// canonicalized — symlinks followed — and the names that do not exist yet are
/// appended to that resolved prefix. A path that exists in full is therefore
/// its canonical path, and one whose tail is missing still lands under the
/// directory its existing ancestors physically live in, rather than under the
/// names they are spelled with.
///
/// A `..` is applied where the kernel would apply it: to the resolved prefix
/// when nothing is missing (so it follows a symlink before it climbs), and to
/// the last missing name otherwise (a directory that does not exist cannot be
/// a link, so the two cancel). No `..` is ever appended to a resolved prefix,
/// and a path whose `..` leaves the tail is still read under the physical
/// ancestor, never under its spelling. That matters wherever a spelling and a
/// physical path differ (macOS `/var` and `/tmp`, a symlinked home): a
/// containment check compares this answer against protected roots resolved the
/// same way, so a whole-path lexical fallback would let a traversal through a
/// missing directory slip past a root spelled through a symlink.
pub fn physical_with_missing_tail(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => return lexical_normalize(path),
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
                if missing.is_empty()
                    && let Ok(canonical) = resolved.join(name).canonicalize()
                {
                    resolved = canonical;
                } else {
                    missing.push(name.to_os_string());
                }
            }
        }
    }
    for name in missing {
        resolved.push(name);
    }
    resolved
}

/// Refuse a folder that filesystem rules cannot name exactly.
///
/// Rules are text and read `*` and `?` as wildcards, so a folder that text
/// cannot name, or whose own path holds a wildcard, gets none. The path as
/// given and the real path both count. Rules that a profile writes keep their
/// wildcards.
///
/// # Errors
/// Returns [`OrbitError::PolicyDenied`] that starts with `what` and the path.
pub fn refuse_unnameable_root(what: &str, given: &Path) -> Result<(), OrbitError> {
    for root in [given, physical_with_missing_tail(given).as_path()] {
        let Some(text) = root.to_str() else {
            return Err(OrbitError::PolicyDenied(format!(
                "{what} `{}` is not valid UTF-8, so no filesystem rule can name it; rename or \
                 move the folder",
                root.display()
            )));
        };
        if text.contains(['*', '?']) {
            return Err(OrbitError::PolicyDenied(format!(
                "{what} `{text}` contains `*` or `?`, which filesystem rules read as wildcards; \
                 rename or move the folder"
            )));
        }
    }
    Ok(())
}

/// Collapse `.` and `..` by name alone, without asking the filesystem.
///
/// Used for a path no existing ancestor can resolve, and for comparisons that
/// must not depend on what happens to exist on this host.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Canonicalize `path`, or when that fails collapse `.` and `..` by name.
pub fn normalize_path(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| lexical_normalize(path))
}

/// Resolve symlinks in `path`, tolerating a not-yet-existing tail (writes /
/// creates): canonicalize the nearest existing ancestor and rejoin the missing
/// components. [ORB-00418]
///
/// A *dangling* symlink reports `exists() == false` (`exists()` follows the
/// link), but an `O_CREAT` open through it creates the link's **target** — so a
/// dangling component is resolved via `read_link` rather than treated as a
/// missing tail. Without this, a dangling link inside an allowed subtree
/// pointing into a denied subtree would pass rule matching while the actual
/// write landed at the denied target.
///
/// Shared by `orbit-policy`'s rule matching and `orbit-tools`' workspace-boundary
/// check so the two enforcement layers cannot drift.
pub fn resolve_symlinks(path: &Path) -> Result<PathBuf, OrbitError> {
    resolve_symlinks_bounded(path, ResolutionMode::Strict)
}

fn resolve_symlinks_bounded(path: &Path, mode: ResolutionMode) -> Result<PathBuf, OrbitError> {
    if path.as_os_str().is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "path has no file name: {}",
            path.display()
        )));
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let cwd = std::env::current_dir()
            .map_err(|error| OrbitError::Io(format!("current_dir: {error}")))?;
        cwd.join(path)
    };

    match absolute.canonicalize() {
        Ok(canonical) => return Ok(canonical),
        Err(error) if should_walk_after_canonicalize_error(&error, mode) => {}
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "canonicalize {}: {error}",
                path.display()
            )));
        }
    }

    let mut pending = Vec::new();
    push_components_reversed(&mut pending, &absolute);

    let mut resolved = PathBuf::new();
    let mut resolved_canonicalized = false;
    let mut missing: Vec<OsString> = Vec::new();
    let mut follows = 0usize;

    while let Some(component) = pending.pop() {
        match component {
            PendingComponent::Prefix(prefix) => {
                resolved.push(prefix);
                resolved_canonicalized = false;
            }
            PendingComponent::RootDir => {
                resolved.push(Component::RootDir.as_os_str());
                resolved_canonicalized = false;
            }
            PendingComponent::ParentDir => {
                if missing.pop().is_none() {
                    resolved.pop();
                }
            }
            PendingComponent::Normal(name) => {
                if !missing.is_empty() {
                    missing.push(name);
                    continue;
                }

                let candidate = resolved.join(&name);
                match candidate.symlink_metadata() {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        follows += 1;
                        if follows > MAX_SYMLINK_FOLLOWS {
                            return Err(OrbitError::InvalidInput(format!(
                                "too many levels of symbolic links resolving {}",
                                path.display()
                            )));
                        }
                        let target = candidate.read_link().map_err(|error| {
                            OrbitError::Io(format!("read_link {}: {error}", candidate.display()))
                        })?;
                        if target.is_absolute() {
                            resolved.clear();
                            resolved_canonicalized = false;
                            push_components_reversed(&mut pending, &target);
                        } else if target.has_root() {
                            // Root-relative target (Windows `\...`): preserve
                            // the current prefix via `Path::join`.
                            let rooted = resolved.join(&target);
                            resolved.clear();
                            resolved_canonicalized = false;
                            push_components_reversed(&mut pending, &rooted);
                        } else {
                            push_components_reversed(&mut pending, &target);
                        }
                    }
                    Ok(_) => match candidate.canonicalize() {
                        Ok(canonical) => {
                            resolved = canonical;
                            resolved_canonicalized = true;
                        }
                        Err(error)
                            if mode == ResolutionMode::Lenient
                                || is_missing_component_error(&error) =>
                        {
                            missing.push(name);
                        }
                        Err(error) => {
                            return Err(OrbitError::Io(format!(
                                "canonicalize {}: {error}",
                                candidate.display()
                            )));
                        }
                    },
                    Err(error)
                        if mode == ResolutionMode::Lenient
                            || is_missing_component_error(&error) =>
                    {
                        missing.push(name);
                    }
                    Err(error) => {
                        return Err(OrbitError::Io(format!(
                            "symlink_metadata {}: {error}",
                            candidate.display()
                        )));
                    }
                }
            }
        }
    }

    if !resolved_canonicalized && !resolved.as_os_str().is_empty() {
        resolved = resolved.canonicalize().map_err(|error| {
            OrbitError::Io(format!("canonicalize {}: {error}", resolved.display()))
        })?;
    }
    for name in missing {
        resolved.push(name);
    }
    Ok(resolved)
}

fn push_components_reversed(pending: &mut Vec<PendingComponent>, path: &Path) {
    for component in path.components().rev() {
        match component {
            Component::Prefix(prefix) => {
                pending.push(PendingComponent::Prefix(prefix.as_os_str().to_os_string()));
            }
            Component::RootDir => pending.push(PendingComponent::RootDir),
            Component::CurDir => {}
            Component::ParentDir => pending.push(PendingComponent::ParentDir),
            Component::Normal(name) => {
                pending.push(PendingComponent::Normal(name.to_os_string()));
            }
        }
    }
}

fn is_missing_component_error(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

fn is_symlink_loop_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(windows)]
    {
        const ERROR_CANT_RESOLVE_FILENAME: i32 = 1921;
        error.raw_os_error() == Some(ERROR_CANT_RESOLVE_FILENAME)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}

fn should_walk_after_canonicalize_error(error: &std::io::Error, mode: ResolutionMode) -> bool {
    mode == ResolutionMode::Lenient
        || is_missing_component_error(error)
        || is_symlink_loop_error(error)
}

/// Split a path into the deepest ancestor that already exists and the
/// components that do not, canonicalize that ancestor, and rejoin them.
///
/// Canonicalizing resolves every symlink on the existing part, which is what
/// makes the result usable as a containment decision: whatever the caller does
/// next happens at the real location, not at the name it was given. Only a
/// `NotFound` moves the walk to the parent; any other failure (permission,
/// a non-directory ancestor, a symlink loop) is returned as
/// [`OrbitError::Io`]. `Ok(None)` means the walk ran out of ancestors, or met
/// a component with no file name (such as `..`); callers phrase their own
/// rejection.
pub fn canonicalize_existing_prefix_checked(path: &Path) -> Result<Option<PathBuf>, OrbitError> {
    let mut existing = path.to_path_buf();
    let mut missing = Vec::<OsString>::new();

    let canonical_existing = loop {
        match existing.canonicalize() {
            Ok(canonical) => break canonical,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = existing.file_name() else {
                    return Ok(None);
                };
                missing.push(name.to_os_string());
                if !existing.pop() {
                    return Ok(None);
                }
            }
            Err(error) => {
                return Err(OrbitError::Io(format!(
                    "inspect path ancestor `{}`: {error}",
                    existing.display()
                )));
            }
        }
    };

    let mut resolved = canonical_existing;
    for component in missing.iter().rev() {
        resolved.push(component);
    }
    Ok(Some(resolved))
}

/// Canonicalize the longest existing ancestor, resolving symlinks (including
/// dangling ones, bounded by `MAX_SYMLINK_FOLLOWS`), then append the missing
/// tail.
///
/// Returns the original path if no ancestor can be canonicalized or if symlink
/// resolution exceeds `MAX_SYMLINK_FOLLOWS`.
///
/// This is not a lenient wrapper of [`canonicalize_existing_prefix_checked`]:
/// it moves past *any* per-component error, not just `NotFound`, so a path
/// under a regular file or an unreadable directory still resolves against a
/// higher ancestor; and it applies a `..` in the missing tail (cancelling the
/// missing name before it and re-resolving any subsequent existing components
/// or symlinks, as in [`resolve_symlinks`]).
pub fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    resolve_symlinks_bounded(path, ResolutionMode::Lenient).unwrap_or_else(|_| path.to_path_buf())
}
