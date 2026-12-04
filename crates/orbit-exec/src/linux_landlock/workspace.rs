//! Grant helpers for carving read and write restrictions out of Landlock paths.

use orbit_common::OrbitError;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::LandlockPathGrant;
use super::grants::LandlockGrant;

/// Grant `root` while leaving every path in `denied` without a readable
/// ancestor. Used by the host grants, which carve credential files out of an
/// otherwise readable tool state directory from a fixed file list rather than
/// from a rule set.
pub(super) fn carve_out(
    root: &Path,
    denied: &BTreeSet<PathBuf>,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    carve_out_beneath(root, denied, &mut BTreeSet::new())
}

/// Grant `root` while leaving every denied path beneath it with no grant at
/// all — not even a listable ancestor.
///
/// [`carve_out`] leaves the directory holding a denied path granted list-only,
/// which is right for a credential *file* beside readable siblings: the
/// directory still has to be listable for the tool that owns it to work. A
/// denied *directory* needs more, because Landlock rights apply down the whole
/// hierarchy: a list-only ancestor would let the child enumerate the denied
/// directory's contents, which for a directory of credentials is most of the
/// disclosure. Here every allowed child is granted in its own right and no
/// ancestor of a denied path is granted anything, so listing it is refused
/// too. The cost is that the ancestors themselves stop being listable; naming
/// a file inside a denied directory as its own read root is how the one entry
/// a child is entitled to is granted back [ORB-12798].
pub(super) fn carve_out_unlistable(
    root: &Path,
    denied: &BTreeSet<PathBuf>,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    carve_out_unlistable_in(root, denied, &mut BTreeSet::new())
}

fn carve_out_unlistable_in(
    root: &Path,
    denied: &BTreeSet<PathBuf>,
    walked: &mut BTreeSet<PathBuf>,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    if denied.contains(root) {
        return Ok(Vec::new());
    }
    if !denied.iter().any(|path| path.starts_with(root)) {
        return Ok(vec![whole_path_grant(root)]);
    }
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    if !enter_dir(walked, root) {
        return Ok(Vec::new());
    }
    let mut grants = Vec::new();
    for child in children_under(root, root)? {
        grants.extend(
            carve_out_unlistable_in(&child, denied, walked)?
                .into_iter()
                .map(LandlockPathGrant::enumerated),
        );
    }
    Ok(grants)
}

/// Grant `root` for an explicit boundary: every `unlistable` path keeps no
/// granted ancestor ([`carve_out_unlistable`]), and every `listable` path
/// keeps a list-only one ([`carve_out`]).
///
/// The two answer different owners. `unlistable` holds host trees — callback
/// sessions, grant witnesses, other plugins' state — whose names are part of
/// what is protected. `listable` holds workspace paths excluded from a
/// brokered agent call; their containing directories remain listable, so the
/// backend applies the same access shape. With no `listable` path this is
/// exactly [`carve_out_unlistable`].
pub(super) fn carve_out_boundary(
    root: &Path,
    unlistable: &BTreeSet<PathBuf>,
    listable: &BTreeSet<PathBuf>,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    carve_out_boundary_in(root, unlistable, listable, &mut BTreeSet::new())
}

fn carve_out_boundary_in(
    root: &Path,
    unlistable: &BTreeSet<PathBuf>,
    listable: &BTreeSet<PathBuf>,
    walked: &mut BTreeSet<PathBuf>,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    if listable.is_empty() {
        return carve_out_unlistable(root, unlistable);
    }
    if unlistable.contains(root) || listable.contains(root) {
        return Ok(Vec::new());
    }
    if !unlistable.iter().any(|path| path.starts_with(root)) {
        return carve_out(root, listable);
    }
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    if !enter_dir(walked, root) {
        return Ok(Vec::new());
    }
    let mut grants = Vec::new();
    for child in children_under(root, root)? {
        grants.extend(
            carve_out_boundary_in(&child, unlistable, listable, walked)?
                .into_iter()
                .map(LandlockPathGrant::enumerated),
        );
    }
    Ok(grants)
}

/// Narrow grants compiled without the boundary's restrictions — the host
/// runtime and tool state set — so none of them reaches a path in
/// `unlistable` or `listable`.
///
/// Landlock grants are a union, so a host grant on a tree above a read deny
/// would hand back what [`carve_out_boundary`] withheld from the boundary's
/// own roots: `$GH_CONFIG_DIR` or `$ORBIT_ROOT` granted whole beside a deny on
/// that tree. A grant at or inside a restriction is dropped and a read tree
/// above one is carved like a boundary root. A list-only grant above an
/// `unlistable` path is dropped as well, because listing reaches the whole
/// hierarchy beneath it; its allowed children already carry their own grants.
pub(super) fn carve_out_grants(
    grants: Vec<LandlockPathGrant>,
    unlistable: &BTreeSet<PathBuf>,
    listable: &BTreeSet<PathBuf>,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    let mut carved = Vec::new();
    for grant in grants {
        if !overlaps_read_restriction(&grant.path, unlistable, listable) {
            carved.push(grant);
        } else if contained_in_read_restriction(&grant.path, unlistable, listable) {
            continue;
        } else if grant.grant == LandlockGrant::ReadTree {
            carved.extend(carve_out_boundary(&grant.path, unlistable, listable)?);
        } else if grant.grant == LandlockGrant::ListOnly
            && !covers_restriction(&grant.path, unlistable)
        {
            carved.push(grant);
        }
    }
    Ok(carved)
}

/// Grant `root` writable without a readable ancestor over any path in
/// `unlistable` or `listable`.
///
/// A read-write directory grant includes read rights and applies to
/// everything beneath the directory, so a write root at, above or inside a
/// read restriction would undo the read carve. Such a root is granted write
/// rights only. Each child that does not meet a restriction is granted
/// read-write in its own right. A
/// restriction that does not exist yet still removes read from its
/// ancestors, so a name created there after spawn is not readable either.
/// Write rights cannot be taken back from a descendant once an ancestor has
/// them: the excluded subtree stays writable.
///
/// `reallowed` holds the read roots the boundary names strictly inside an
/// `unlistable` path. A write root at or beneath one of them is already
/// readable through that read root, so it is granted read-write whole.
pub(super) fn carve_out_write(
    root: &Path,
    unlistable: &BTreeSet<PathBuf>,
    listable: &BTreeSet<PathBuf>,
    reallowed: &BTreeSet<PathBuf>,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    // The one write root a restriction does not withhold read from is one the
    // boundary re-allows for reading by name: the plugin's own state
    // directory, `state/plugins/<ns>` inside the unreadable `state/plugins`.
    // Any other write root inside a restriction stays write-only, or its
    // grant would reopen what the read restriction withholds [ORB-20350].
    if reallowed_write_island(root, unlistable, listable, reallowed) {
        return Ok(vec![whole_write_grant(root)]);
    }
    carve_out_write_in(root, unlistable, listable, &mut BTreeSet::new())
}

/// Whether compiling `path` has to withhold read because it meets a
/// restriction. A write root inside a read root the boundary re-allows does
/// not.
pub(super) fn write_read_is_carved(
    path: &Path,
    unlistable: &BTreeSet<PathBuf>,
    listable: &BTreeSet<PathBuf>,
    reallowed: &BTreeSet<PathBuf>,
) -> bool {
    overlaps_read_restriction(path, unlistable, listable)
        && !reallowed_write_island(path, unlistable, listable, reallowed)
}

/// `path` is at or beneath a `reallowed` read root and is not itself at or
/// above a restriction.
fn reallowed_write_island(
    path: &Path,
    unlistable: &BTreeSet<PathBuf>,
    listable: &BTreeSet<PathBuf>,
    reallowed: &BTreeSet<PathBuf>,
) -> bool {
    let inside = reallowed.iter().any(|root| path.starts_with(root));
    let covers = covers_restriction(path, unlistable) || covers_restriction(path, listable);
    inside && !covers
}

fn covers_restriction(path: &Path, restrictions: &BTreeSet<PathBuf>) -> bool {
    restrictions
        .iter()
        .any(|restriction| restriction == path || restriction.starts_with(path))
}

fn carve_out_write_in(
    root: &Path,
    unlistable: &BTreeSet<PathBuf>,
    listable: &BTreeSet<PathBuf>,
    walked: &mut BTreeSet<PathBuf>,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    if !overlaps_read_restriction(root, unlistable, listable) {
        return Ok(vec![whole_write_grant(root)]);
    }
    // Inside a restriction, or a file that cannot hold a descendant: one
    // write-only rule. Walking further would only risk a read-write grant
    // on something the restriction already covers.
    if contained_in_read_restriction(root, unlistable, listable) || !root.is_dir() {
        return Ok(vec![write_only_grant(root)]);
    }
    if !enter_dir(walked, root) {
        return Ok(Vec::new());
    }
    let mut grants = vec![LandlockPathGrant::write_only_tree(root.to_path_buf())];
    for child in children_under(root, root)? {
        grants.extend(
            carve_out_write_in(&child, unlistable, listable, walked)?
                .into_iter()
                .map(LandlockPathGrant::enumerated),
        );
    }
    Ok(grants)
}

/// Whether granting read on `path` would expose a restriction, or `path` is
/// itself inside one.
pub(super) fn overlaps_read_restriction(
    path: &Path,
    unlistable: &BTreeSet<PathBuf>,
    listable: &BTreeSet<PathBuf>,
) -> bool {
    restriction_meets(path, unlistable) || restriction_meets(path, listable)
}

fn contained_in_read_restriction(
    path: &Path,
    unlistable: &BTreeSet<PathBuf>,
    listable: &BTreeSet<PathBuf>,
) -> bool {
    restriction_contains(path, unlistable) || restriction_contains(path, listable)
}

fn restriction_meets(path: &Path, restrictions: &BTreeSet<PathBuf>) -> bool {
    restrictions
        .iter()
        .any(|restriction| path.starts_with(restriction) || restriction.starts_with(path))
}

fn restriction_contains(path: &Path, restrictions: &BTreeSet<PathBuf>) -> bool {
    restrictions
        .iter()
        .any(|restriction| path == restriction || path.starts_with(restriction))
}

fn whole_write_grant(path: &Path) -> LandlockPathGrant {
    if path.is_dir() {
        LandlockPathGrant::write_tree(path.to_path_buf())
    } else {
        LandlockPathGrant::write_file(path.to_path_buf())
    }
}

fn write_only_grant(path: &Path) -> LandlockPathGrant {
    if path.is_dir() {
        LandlockPathGrant::write_only_tree(path.to_path_buf())
    } else {
        LandlockPathGrant::write_only_file(path.to_path_buf())
    }
}

/// Grant `root` while leaving every denied path beneath it without a readable ancestor.
fn carve_out_beneath(
    root: &Path,
    denied: &BTreeSet<PathBuf>,
    walked: &mut BTreeSet<PathBuf>,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    if denied.contains(root) {
        return Ok(Vec::new());
    }
    if !denied.iter().any(|path| path.starts_with(root)) {
        return Ok(vec![whole_path_grant(root)]);
    }
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    if !enter_dir(walked, root) {
        return Ok(Vec::new());
    }

    let mut grants = vec![LandlockPathGrant::list_only(root.to_path_buf())];
    for child in children_under(root, root)? {
        grants.extend(
            carve_out_beneath(&child, denied, walked)?
                .into_iter()
                .map(LandlockPathGrant::enumerated),
        );
    }
    Ok(grants)
}

fn whole_path_grant(path: &Path) -> LandlockPathGrant {
    if path.is_dir() {
        LandlockPathGrant::read_tree(path.to_path_buf())
    } else {
        LandlockPathGrant::read_file(path.to_path_buf())
    }
}

/// Canonical children of `dir`, dropping any entry that resolves outside
/// `boundary`. A symlink pointing outside the confined root must not smuggle
/// that path into the ruleset; access is decided at the resolved location.
///
/// A directory symlink is returned as its canonical target. That target may
/// be `dir` itself (`loop -> .`) or another directory this walk has already
/// entered, and the canonical path does not grow, so the kernel `ELOOP`
/// limit never stops the walk. Recursive callers bound that with
/// [`enter_dir`]: the first visit grants the target, and a later alias of
/// the same directory is not entered again.
///
/// This runs during Landlock grant compilation and avoids per-entry syscalls:
/// `dir` is already canonical, which makes a
/// non-symlink child canonical by construction, and the entry kind comes from
/// the directory read itself. Only a symlink pays for full resolution.
///
/// An unreadable directory yields nothing rather than failing the whole
/// compilation: the child could not have read it either.
fn children_under(boundary: &Path, dir: &Path) -> Result<Vec<PathBuf>, OrbitError> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut children = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            OrbitError::Io(format!("read landlock path `{}`: {error}", dir.display()))
        })?;
        let symlinked = entry.file_type().is_ok_and(|kind| kind.is_symlink());
        let path = if symlinked {
            let Ok(resolved) = entry.path().canonicalize() else {
                continue;
            };
            resolved
        } else {
            entry.path()
        };
        if path.starts_with(boundary) {
            children.push(path);
        }
    }
    Ok(children)
}

/// Whether `dir` is new to this walk.
///
/// Keys are the canonical paths [`children_under`] already returns. A second
/// sighting is an alias (or a cycle back to one), not a new tree: its
/// children were listed on the first visit, which is what keeps an in-bound
/// alias's grants while a cycle terminates.
fn enter_dir(walked: &mut BTreeSet<PathBuf>, dir: &Path) -> bool {
    walked.insert(dir.to_path_buf())
}
