use orbit_common::{OrbitError, tracing};
use orbit_types::policy::ResolvedFsProfile;
use std::path::{Path, PathBuf};

use super::MacosNetworkAccess;
use super::profile::{HOST_SCRATCH_WRITE_ROOTS, macos_plugin_implicit_write_dirs};
use crate::credential_paths::profile_grants_write;
use crate::macos_sandbox::sbpl_filter;

fn writable_rule_anchors(rules: &ResolvedFsProfile) -> Result<Vec<(PathBuf, bool)>, OrbitError> {
    rules
        .modify
        .iter()
        .filter(|rule| !rule.starts_with('!'))
        .map(|rule| sbpl_filter::rule_anchor(rule))
        .collect()
}

fn covers_entry(writable: &[(PathBuf, bool)], entry: &Path) -> bool {
    writable
        .iter()
        .any(|(root, matched)| entry.starts_with(root) && (*matched || entry != root))
}

fn collect_existing_ancestor_pins<'a>(
    ancestors: impl Iterator<Item = &'a Path>,
    is_writable: impl Fn(&Path) -> bool,
    pins: &mut std::collections::BTreeSet<PathBuf>,
) {
    pins.extend(
        ancestors
            .filter(|entry| is_writable(entry) && entry.symlink_metadata().is_ok())
            .map(Path::to_path_buf),
    );
}

/// Deny writes to each existing writable ancestor entry of a `modify` deny.
///
/// Seatbelt matches pathnames, and a rename is checked against the moved
/// entry only, never its descendants. Without these clauses a process could
/// move a writable directory holding a denied path aside (a worktree holding
/// its `.git` pointer, say), rewrite the path at its new name, and move the
/// directory back. A `literal` deny covers the entry itself, so it can be
/// neither renamed nor replaced, while names beneath it keep the answer of
/// their own rules. This mirrors the Linux compiler, which binds the same
/// ancestors as mount points.
///
/// Writable means beneath a positive `modify` rule or strictly beneath a host
/// scratch root.
///
/// A glob deny is anchored at the directory above its first wildcard, but its
/// regex reaches entries at any depth below it, so pinning the anchor's
/// ancestors alone would leave a subdirectory holding a match free to move.
/// Each existing match is therefore expanded at compile time and its writable
/// ancestors up to the anchor are pinned too, so a subdirectory holding a
/// `.env` cannot be moved out of `**/.env`'s reach and back. A name created
/// after compile gets no pins. Negated `read` rules pin the same ancestors, so
/// a read-denied match cannot be carried out of its read deny either. The
/// match itself is not pinned: that would also deny writing it, and a rename
/// out of it or a swap would still get through. The `file-write-unlink` deny
/// beside its read deny holds it instead (see `emit_read_deny`).
pub(super) fn emit_denied_ancestor_pins(
    rules: &ResolvedFsProfile,
    scratch_roots: &[&str],
    out: &mut String,
) -> Result<(), OrbitError> {
    let writable = writable_rule_anchors(rules)?;
    // A set, since two spellings of one scratch root resolve to one directory.
    let scratch_roots: std::collections::BTreeSet<PathBuf> = scratch_roots
        .iter()
        .map(|root| orbit_common::fs::physical::physical_with_missing_tail(Path::new(root)))
        .collect();
    let is_writable = |entry: &Path| {
        covers_entry(&writable, entry)
            || scratch_roots
                .iter()
                .any(|scratch| entry.starts_with(scratch) && entry != scratch)
    };
    let denies = rules
        .modify
        .iter()
        .filter_map(|rule| rule.strip_prefix('!'))
        .map(|rule| (rule, true))
        .chain(
            rules
                .read
                .iter()
                .filter_map(|rule| rule.strip_prefix('!'))
                .map(|rule| (rule, false)),
        );
    let mut pins = std::collections::BTreeSet::new();
    let mut globs = Vec::new();
    // Each search root is walked once, however many globs share it: the
    // default policy carries eight `.env` globs rooted at the workspace.
    let mut globs_by_search_root: std::collections::BTreeMap<PathBuf, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (denied, denies_write) in denies {
        let (root, matched) = sbpl_filter::rule_anchor(denied)?;
        collect_existing_ancestor_pins(
            root.ancestors().skip(usize::from(matched)),
            is_writable,
            &mut pins,
        );
        let Some(regex) = sbpl_filter::glob_deny_matcher(rules, denied)? else {
            continue;
        };
        // Only matches under a writable directory can be moved, so search the
        // glob's root when it is writable and otherwise only the positive
        // `modify` roots and the host scratch roots at or beneath it.
        let search_roots: std::collections::BTreeSet<PathBuf> = if is_writable(&root) {
            std::iter::once(root.clone()).collect()
        } else {
            writable
                .iter()
                .map(|(writable_root, _)| writable_root)
                .chain(&scratch_roots)
                .filter(|writable_root| writable_root.starts_with(&root))
                .cloned()
                .collect()
        };
        for search_root in search_roots {
            globs_by_search_root
                .entry(search_root)
                .or_default()
                .push(globs.len());
        }
        globs.push((root, regex, denies_write));
    }
    for (search_root, indices) in globs_by_search_root {
        let mut entries = Vec::new();
        collect_entries(&search_root, &mut entries)?;
        for path in entries {
            let rendered = path.to_string_lossy();
            for &index in &indices {
                let (root, regex, denies_write) = &globs[index];
                if !regex.is_match(&rendered) {
                    continue;
                }
                for entry in path.ancestors().skip(1) {
                    if entry == root {
                        break;
                    }
                    // A write deny already covers an ancestor its own regex
                    // matches; a read deny does not stop that ancestor's rename.
                    if *denies_write && regex.is_match(&entry.to_string_lossy()) {
                        continue;
                    }
                    if is_writable(entry) {
                        pins.insert(entry.to_path_buf());
                    }
                }
            }
        }
    }
    emit_literal_write_denies(pins, out);
    Ok(())
}

fn emit_literal_write_denies(pins: std::collections::BTreeSet<PathBuf>, out: &mut String) {
    for entry in pins {
        out.push_str(&format!(
            "(deny file-write* (literal \"{}\"))\n",
            sbpl_filter::sbpl_escape(&entry.display().to_string())
        ));
    }
}

/// Append every existing entry strictly beneath `dir`. Symlinks are not
/// followed: Seatbelt checks the physical path a write lands on, which is the
/// walked one only for a non-link entry. A permission-denied listing is
/// skipped with a warning; other unexpected listing failures remain errors.
fn collect_entries(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), OrbitError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            tracing::warn!(
                target: "orbit.sandbox.macos",
                directory = %dir.display(),
                "skipping unreadable directory while compiling macOS sandbox glob denies"
            );
            return Ok(());
        }
        Err(error) => {
            return Err(OrbitError::Execution(format!(
                "list `{}` for macOS sandbox glob denies: {error}",
                dir.display()
            )));
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                tracing::warn!(
                    target: "orbit.sandbox.macos",
                    directory = %dir.display(),
                    "skipping unreadable directory while compiling macOS sandbox glob denies"
                );
                return Ok(());
            }
            Err(error) => {
                return Err(OrbitError::Execution(format!(
                    "list `{}` for macOS sandbox glob denies: {error}",
                    dir.display()
                )));
            }
        };
        let path = entry.path();
        out.push(path.clone());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect_entries(&path, out)?;
        }
    }
    Ok(())
}

/// Deny reads of every path `filter` matches, and deny unlinking each of them.
///
/// Seatbelt checks a rename against the moved entry's own name only. Under a
/// read deny alone, a child that may write the surrounding tree can rename a
/// denied entry, move a file or directory out of it, or swap it with a
/// readable sibling by `renameatx_np` (`RENAME_SWAP`), and read it at the new
/// name. `file-write-unlink` is the operation each of those moves needs on
/// its source, so denying it holds every matched entry at its name, while
/// appending to a denied file or creating a name inside a denied directory
/// keeps the answer of the write rules. A `file-write*` deny on the entry
/// would stop only the first move and would also deny writing it.
///
/// The cost: a read-denied entry cannot be deleted, nor replaced by renaming
/// another file onto it, so an editor that saves a read-denied `.env` by
/// rename fails. The clause sits with the read denies, after every write
/// allow, so last-match-wins makes it outrank them.
pub(super) fn emit_read_deny(filter: &str, out: &mut String) {
    out.push_str(&format!(
        "(deny file-read* {filter})\n(deny file-write-unlink {filter})\n"
    ));
}

pub(super) fn emit_read_deny_subpath(path: &str, out: &mut String) {
    emit_read_deny(
        &format!("(subpath \"{}\")", sbpl_filter::sbpl_escape(path)),
        out,
    );
}

/// Deny reads of exactly one path. Used for a credential *file* that sits
/// beside granted siblings, where `subpath` would be the wrong shape.
pub(super) fn emit_read_deny_literal(path: &str, out: &mut String) {
    emit_read_deny(
        &format!("(literal \"{}\")", sbpl_filter::sbpl_escape(path)),
        out,
    );
}

pub(super) fn emit_subpath_mask(path: &str, out: &mut String) {
    out.push_str(&format!(
        "(deny file-read* file-write* (subpath \"{0}\"))\n\
         (deny network-outbound (remote unix-socket (subpath \"{0}\")))\n",
        sbpl_filter::sbpl_escape(path)
    ));
}

/// Append the plugin network clause to a compiled profile.
///
/// [`compile_macos_sandbox_profile`](super::compile_macos_sandbox_profile) allows the network
/// unconditionally, which
/// is right for an agent CLI that must reach its provider. A plugin backend
/// gets what its manifest declared and the operator granted, so the narrower
/// modes are appended *after* the broad allow: SBPL is last-match-wins, so
/// the deny takes effect and the loopback re-allows sit on top of it, followed
/// by any outbound Unix-socket masks already compiled into the profile.
pub fn append_macos_network_access(profile: &mut String, access: MacosNetworkAccess) {
    match access {
        MacosNetworkAccess::Any => {}
        MacosNetworkAccess::None => profile.push_str("(deny network*)\n"),
        MacosNetworkAccess::Loopback => {
            // A quoted path may contain newlines; find the closing quote rather
            // than treating each line as a complete Seatbelt clause.
            let mut socket_denies = Vec::new();
            let marker = "(deny network-outbound (remote unix-socket (subpath \"";
            let text = profile.as_str();
            let mut quoted = false;
            let mut escaped = false;
            let mut start = None;
            for (index, c) in text.char_indices() {
                if !quoted && text[index..].starts_with(marker) {
                    start = Some(index);
                }
                if escaped {
                    escaped = false;
                } else if quoted && c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    quoted = !quoted;
                    if !quoted && let Some(begin) = start.take() {
                        let end = index + 1;
                        if text[end..].starts_with(")))") {
                            socket_denies.push(text[begin..end + 3].to_owned());
                        }
                    }
                }
            }
            profile.push_str("(deny network*)\n");
            profile.push_str("(allow network* (local ip \"localhost:*\"))\n");
            profile.push_str("(allow network* (remote ip \"localhost:*\"))\n");
            profile.push_str("(allow network* (local unix-socket))\n");
            profile.push_str("(allow network* (remote unix-socket))\n");
            for deny in socket_denies {
                profile.push_str(&deny);
                profile.push('\n');
            }
        }
    }
}

/// Deny every read, write and outbound Unix socket connection beneath
/// `subpaths` in a compiled profile.
///
/// Appended after everything else the profile allows, so under SBPL's
/// last-match-wins the denial is final: no earlier `modify` grant, runtime
/// re-allow or provider carve-out reaches back into these trees. Each path is
/// resolved physically first, because Seatbelt matches the kernel's
/// `/private/var` path even when a caller supplied `/var`. The existing
/// directories above each tree are pinned first (see `emit_mask_pins`).
pub fn append_macos_subpath_mask(profile: &mut String, subpaths: &[PathBuf]) {
    let masked = physical_paths(subpaths);
    emit_mask_pins(masked.iter().map(PathBuf::as_path), profile);
    for path in &masked {
        emit_subpath_mask(&path.display().to_string(), profile);
    }
}

fn physical_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|path| orbit_common::fs::physical::physical_with_missing_tail(path))
        .collect()
}

/// Deny writes to each existing directory above a masked path, so the path
/// keeps the name its mask is written for.
///
/// A mask is not told what the profile it joins grants, so every ancestor is
/// pinned, writable or not: the clause changes nothing for one that no rule
/// grants. The host scratch roots and what is above them are left out, since
/// they sit in directories no profile grants. The clause covers the directory
/// entry itself, and names beneath it keep the answer of their own rules.
pub(super) fn emit_mask_pins<'a>(masked: impl Iterator<Item = &'a Path>, out: &mut String) {
    let mut pins = std::collections::BTreeSet::new();
    for path in masked {
        collect_existing_ancestor_pins(
            path.ancestors().skip(1),
            |entry| {
                !HOST_SCRATCH_WRITE_ROOTS
                    .iter()
                    .any(|scratch| Path::new(scratch).starts_with(entry))
            },
            &mut pins,
        );
    }
    emit_literal_write_denies(pins, out);
}

/// Deny every read and write of exactly the files in `files` in a compiled
/// profile.
///
/// The single-file counterpart of [`append_macos_subpath_mask`], appended
/// last for the same reason. A file that does not exist yet is denied all the
/// same, so one created during the run stays hidden. Each path is resolved
/// physically first and what holds it is pinned, as for the subpath mask.
pub fn append_macos_file_mask(profile: &mut String, files: &[PathBuf]) {
    let masked = physical_paths(files);
    emit_mask_pins(masked.iter().map(PathBuf::as_path), profile);
    for path in &masked {
        profile.push_str(&format!(
            "(deny file-read* file-write* (literal \"{}\"))\n",
            sbpl_filter::sbpl_escape(&path.display().to_string())
        ));
    }
}

/// Append a plugin's read carve-outs to a compiled profile.
///
/// [`compile_macos_sandbox_profile`](super::compile_macos_sandbox_profile) allows reads broadly,
/// which is right for
/// an agent CLI. A plugin backend must not read the host's callback sessions,
/// its grant witnesses or another plugin's state, so those subpaths are
/// denied here — after the broad allow, where SBPL's last-match-wins makes
/// the denial stick.
///
/// `readable_subpaths` and `readable_files` are re-allowed after the denies:
/// a confined backend keeps its *own* state tree whole, and a read grant on
/// its own callback session record and grant witness — the single files
/// inside a denied directory it is entitled to — and nothing else there.
/// Their ancestors inside a denied tree receive only literal metadata reads,
/// so path resolution can traverse them without listing the tree or reading
/// sibling content.
///
/// Each denied tree also denies `file-write-unlink`, as every compiled read
/// deny does, so an entry in it cannot be renamed, moved out or swapped and
/// then read where a write grant or host scratch covers it. A re-allowed
/// readable tree is left out of that deny: it is readable at any name, and a
/// plugin that may write its own state keeps deleting and replacing files
/// there.
///
/// Pin existing writable ancestors of the denied trees with literal write
/// denies. Use the same environment and rules as the compiled profile so both
/// explicit and implicit directory grants are accounted for.
///
/// Resolve each path physically before emitting it: Seatbelt matches the
/// kernel's `/private/var` path even when a caller supplied `/var`.
///
/// # Errors
///
/// Returns an error if a positive modify rule cannot be resolved.
pub fn append_macos_read_boundary(
    profile: &mut String,
    env: &orbit_common::Env,
    rules: &ResolvedFsProfile,
    denied_subpaths: &[PathBuf],
    readable_subpaths: &[PathBuf],
    readable_files: &[PathBuf],
) -> Result<(), OrbitError> {
    let mut writable = writable_rule_anchors(rules)?;
    writable.extend(
        macos_plugin_implicit_write_dirs(env, profile_grants_write(rules))
            .into_iter()
            .map(|root| {
                let includes_root = !HOST_SCRATCH_WRITE_ROOTS
                    .iter()
                    .any(|scratch| root == Path::new(scratch));
                (
                    orbit_common::fs::physical::physical_with_missing_tail(&root),
                    includes_root,
                )
            }),
    );
    let denied: Vec<PathBuf> = denied_subpaths
        .iter()
        .map(|path| orbit_common::fs::physical::physical_with_missing_tail(path))
        .collect();
    let readable_trees: Vec<PathBuf> = readable_subpaths
        .iter()
        .map(|path| orbit_common::fs::physical::physical_with_missing_tail(path))
        .collect();
    let subpath = |path: &Path| {
        format!(
            "(subpath \"{}\")",
            sbpl_filter::sbpl_escape(&path.display().to_string())
        )
    };
    let mut pins = std::collections::BTreeSet::new();
    for path in &denied {
        collect_existing_ancestor_pins(
            path.ancestors().skip(1),
            |entry| covers_entry(&writable, entry),
            &mut pins,
        );
        let kept: Vec<String> = readable_trees
            .iter()
            .filter(|tree| tree.starts_with(path))
            .map(|tree| format!(" (require-not {})", subpath(tree)))
            .collect();
        if kept.is_empty() {
            emit_read_deny(&subpath(path), profile);
        } else {
            profile.push_str(&format!(
                "(deny file-read* {0})\n(deny file-write-unlink (require-all {0}{1}))\n",
                subpath(path),
                kept.concat()
            ));
        }
    }
    emit_literal_write_denies(pins, profile);
    let readable_leaves: Vec<PathBuf> = readable_files
        .iter()
        .map(|path| orbit_common::fs::physical::physical_with_missing_tail(path))
        .collect();
    let mut metadata_ancestors = std::collections::BTreeSet::new();
    for path in readable_trees.iter().chain(&readable_leaves) {
        for denied_root in &denied {
            if path.starts_with(denied_root) {
                for ancestor in path.ancestors().skip(1) {
                    if !ancestor.starts_with(denied_root) {
                        break;
                    }
                    metadata_ancestors.insert(ancestor.to_path_buf());
                }
            }
        }
    }
    for path in metadata_ancestors {
        profile.push_str(&format!(
            "(allow file-read-metadata (literal \"{}\"))\n",
            sbpl_filter::sbpl_escape(&path.display().to_string())
        ));
    }
    for path in &readable_trees {
        profile.push_str(&format!(
            "(allow file-read* (subpath \"{}\"))\n",
            sbpl_filter::sbpl_escape(&path.display().to_string())
        ));
    }
    for path in &readable_leaves {
        profile.push_str(&format!(
            "(allow file-read* (literal \"{}\"))\n",
            sbpl_filter::sbpl_escape(&path.display().to_string())
        ));
    }
    Ok(())
}
