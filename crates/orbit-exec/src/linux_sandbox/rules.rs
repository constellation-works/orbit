use orbit_common::OrbitError;
use orbit_types::policy::{ResolvedFsProfile, WorkspaceWriteScope, render_glob_path};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::write_grants::compile_rule_regex;

/// The existing paths each glob rule body matches, keyed by that body.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct GlobMatch {
    pub entry: PathBuf,
    pub target: MatchTarget,
}

/// What a matched directory entry resolves to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MatchTarget {
    /// The entry's canonical path.
    Resolved(PathBuf),
    /// The entry is a symlink whose target does not exist; this holds the
    /// link's own contents. It grants and mounts nothing. A later target
    /// creation or retarget changes the match, so the post-run guard still
    /// sees it as a new match.
    Dangling(PathBuf),
}

impl MatchTarget {
    /// The canonical path, or `None` for a dangling link.
    pub(super) fn resolved(&self) -> Option<&Path> {
        match self {
            Self::Resolved(path) => Some(path),
            Self::Dangling(_) => None,
        }
    }
}

pub(super) type GlobMatches<'a> = BTreeMap<&'a str, BTreeSet<GlobMatch>>;

pub(super) fn positive_mount_roots(
    profile: &ResolvedFsProfile,
    expanded: &GlobMatches<'_>,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<Vec<PathBuf>, OrbitError> {
    let mut roots = BTreeSet::new();
    for rule in profile.modify.iter().filter(|rule| !rule.starts_with('!')) {
        for root in mount_paths_for_rule(rule, false, expanded, scope)? {
            roots.insert(root);
        }
    }
    Ok(roots.into_iter().collect())
}

/// The mount sources for one rule body. A non-subtree rule reads the
/// compile's expansion, which must already cover it.
pub(super) fn mount_paths_for_rule(
    rule: &str,
    require_match: bool,
    expanded: &GlobMatches<'_>,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<Vec<PathBuf>, OrbitError> {
    let scoped = scope.filter(|scope| scope.contains_rule(rule));
    if is_exact_or_subtree(rule) {
        let root = rule.strip_suffix("/**").unwrap_or(rule);
        if !Path::new(root).exists() && !require_match {
            return Ok(Vec::new());
        }
        let path = canonical_existing(Path::new(root), "sandbox mount")?;
        if let Some(scope) = scoped {
            validate_write_resolution(scope, Path::new(root), &path)?;
        }
        return Ok(vec![path]);
    }
    let matches = expanded.get(rule).ok_or_else(|| {
        OrbitError::Execution(format!(
            "linux-bwrap modify rule `{rule}` was not expanded before mounting"
        ))
    })?;
    if require_match && matches.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "linux-bwrap modify rule `{rule}` has no existing path to mount"
        )));
    }
    let mut paths = Vec::new();
    let matcher = scoped.map(|_| compile_rule_regex(rule)).transpose()?;
    for entry in matches {
        let Some(path) = entry.target.resolved() else {
            continue;
        };
        if let Some(scope) = scoped {
            validate_write_resolution(scope, &entry.entry, path)?;
            if matcher
                .as_ref()
                .is_some_and(|regex| !regex.is_match(&render_glob_path(path)))
            {
                return Err(OrbitError::PolicyDenied(format!(
                    "workspace write grant `{rule}` does not cover `{}`",
                    path.display()
                )));
            }
        }
        paths.push(path.to_path_buf());
    }
    if require_match && paths.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "linux-bwrap modify rule `{rule}` matches only dangling links, so it has no existing path to mount"
        )));
    }
    Ok(paths)
}

pub(super) fn validate_workspace_write_prefixes(
    profile: &ResolvedFsProfile,
    scope: &WorkspaceWriteScope,
) -> Result<(), OrbitError> {
    for rule in profile
        .modify
        .iter()
        .filter(|rule| scope.contains_rule(rule))
    {
        let prefix = static_prefix(rule);
        let physical = orbit_common::fs::physical::resolve_symlinks(&prefix)?;
        validate_write_resolution(scope, &prefix, &physical)?;
    }
    Ok(())
}

fn validate_write_resolution(
    scope: &WorkspaceWriteScope,
    entry: &Path,
    physical: &Path,
) -> Result<(), OrbitError> {
    if scope.allows_resolution(entry, physical) {
        return Ok(());
    }
    Err(OrbitError::PolicyDenied(format!(
        "workspace write grant `{}` does not retain its authorized physical path",
        entry.display()
    )))
}

pub(super) fn is_narrow_reallow(prior_rules: &[String], rule: &str) -> bool {
    let Some(root) = exact_or_subtree_root(rule) else {
        return false;
    };
    prior_rules
        .iter()
        .filter_map(|prior| prior.strip_prefix('!'))
        .filter_map(exact_or_subtree_root)
        .any(|denied| root != denied && root.starts_with(&denied))
}

pub(super) fn exact_or_subtree_root(rule: &str) -> Option<PathBuf> {
    is_exact_or_subtree(rule).then(|| PathBuf::from(rule.strip_suffix("/**").unwrap_or(rule)))
}

pub(super) fn is_exact_or_subtree(rule: &str) -> bool {
    let body = rule.strip_suffix("/**").unwrap_or(rule);
    !body.contains(['*', '?'])
}

pub(super) fn overlaps_writable_root(rule: &str, roots: &[PathBuf]) -> bool {
    let prefix = static_prefix(rule);
    roots.iter().any(|root| {
        if !(root.starts_with(&prefix) || prefix.starts_with(root)) {
            return false;
        }
        // An existing regular file is bound as a single file: it can be
        // written itself, but it cannot be used to create or rename a
        // sibling, so it overlaps the deny only when the deny glob can
        // name that exact file. The bind-fd sqlite grants
        // (`semantic.db` and its `-wal`/`-shm` sidecars) therefore do not
        // trip a `**/.env` deny, while an exact grant of a `.env` file
        // itself still does. A file with another hard link may also name a
        // denied path, so it cannot be proven separate by matching this path
        // alone and must fail closed. Directory and subtree roots can create
        // any name beneath them and keep the prefix-overlap refusal.
        if root.is_file() {
            #[cfg(unix)]
            {
                let Ok(metadata) = root.metadata() else {
                    return true;
                };
                if metadata.nlink() != 1 {
                    return true;
                }
            }
            return match compile_rule_regex(rule) {
                Ok(regex) => regex.is_match(&render_glob_path(root)),
                Err(_) => true,
            };
        }
        true
    })
}

/// Deny rules that have nothing to `--ro-bind` at spawn: non-subtree globs,
/// and exact/subtree denies whose root is still absent.
///
/// An absent exact/subtree deny with a later nested re-allow is omitted.
/// Grant preparation materializes that re-allow (creating the deny root) so
/// `--ro-bind` can apply; a snapshot taken before that create, such as a
/// standalone [`LinuxBwrapPostRunGuard::capture`], would otherwise
/// false-positive on it. The spawn path snapshots from the argv compile,
/// after preparation, where a materialized root is simply an existing deny.
pub(super) fn post_run_deny_rules(profile: &ResolvedFsProfile) -> Vec<String> {
    profile
        .modify
        .iter()
        .enumerate()
        .filter_map(|(index, rule)| {
            let denied = rule.strip_prefix('!')?;
            if is_exact_or_subtree(denied) {
                let root = denied.strip_suffix("/**").unwrap_or(denied);
                if Path::new(root).exists() || deny_has_nested_reallow(&profile.modify, index) {
                    return None;
                }
            }
            Some(denied.to_string())
        })
        .collect()
}

fn deny_has_nested_reallow(modify: &[String], deny_index: usize) -> bool {
    let Some(denied_root) = modify
        .get(deny_index)
        .and_then(|rule| rule.strip_prefix('!'))
        .and_then(exact_or_subtree_root)
    else {
        return false;
    };
    modify.iter().skip(deny_index + 1).any(|rule| {
        !rule.starts_with('!')
            && exact_or_subtree_root(rule)
                .is_some_and(|root| root != denied_root && root.starts_with(&denied_root))
    })
}

/// Every existing path matched by any of `rules`, from one walk per search
/// root. A matched dangling link contributes its own entry: nothing exists
/// behind it to resolve, and naming the entry keeps it excluded.
pub(super) fn expand_rules(rules: &[String]) -> Result<BTreeSet<PathBuf>, OrbitError> {
    Ok(expand_each_rule(rules.iter().map(String::as_str))?
        .into_values()
        .flatten()
        .map(|entry| match entry.target {
            MatchTarget::Resolved(target) => target,
            MatchTarget::Dangling(_) => entry.entry,
        })
        .collect())
}

/// Every existing path matched by each of `rules`, keyed by rule.
///
/// Rules are grouped by the directory their static prefix resolves to and
/// each such directory is walked once, however many rules share it. The
/// shipped default policy carries four non-subtree denies (`**/.env` and
/// friends) whose prefix is the workspace root, and an argv compile plus the
/// post-run guard need them before and after every sandboxed invocation; one
/// walk per rule per phase made that a dozen full workspace traversals
/// (including `target/` and `.git/`) per agent step.
pub(super) fn expand_each_rule<'a>(
    rules: impl IntoIterator<Item = &'a str>,
) -> Result<GlobMatches<'a>, OrbitError> {
    let mut matches = GlobMatches::new();
    let mut by_root: BTreeMap<PathBuf, Vec<(&str, Regex, PathBuf)>> = BTreeMap::new();
    for rule in rules {
        if matches.contains_key(rule) {
            continue;
        }
        matches.insert(rule, BTreeSet::new());
        let regex = compile_rule_regex(rule)?;
        let prefix = static_prefix(rule);
        let display_root = existing_ancestor(&prefix)?;
        let root = canonical_existing(&display_root, "glob search root")?;
        by_root
            .entry(root)
            .or_default()
            .push((rule, regex, display_root));
    }
    for (root, matchers) in by_root {
        let mut candidates = Vec::new();
        walk_paths(&root, &mut candidates)?;
        for candidate in candidates {
            let rendered = render_glob_path(&candidate);
            let relative = candidate.strip_prefix(&root).map_err(|error| {
                OrbitError::Execution(format!(
                    "glob candidate `{}` must remain beneath search root `{}`: {error}",
                    candidate.display(),
                    root.display()
                ))
            })?;
            // Canonicalize a candidate at most once, however many rules it hits.
            let mut canonical: Option<MatchTarget> = None;
            for (rule, regex, display_root) in &matchers {
                if regex.is_match(&rendered)
                    || regex.is_match(&render_glob_path(&join_below(display_root, relative)))
                {
                    let path = match &canonical {
                        Some(path) => path,
                        None => canonical.insert(match_target(&candidate)?),
                    };
                    matches.entry(rule).or_default().insert(GlobMatch {
                        entry: candidate.clone(),
                        target: path.clone(),
                    });
                }
            }
        }
    }
    Ok(matches)
}

/// Every existing path that a glob tail matches below a directory given as
/// a path.
///
/// Each rule is a directory and a tail. The directory is never read as glob
/// text: it is walked as the path it is, so a `*`, a `?`, a backslash or a
/// byte that is not UTF-8 in its name is itself. The tail is in the profile
/// grammar, starts with `/`, and is matched against each path below the
/// directory, written from that directory with a leading `/`; the directory
/// itself is the empty text. A directory that does not exist, or whose path
/// crosses a non-directory, holds nothing to match. Rules that share a
/// directory share one walk. A matched dangling link contributes its own
/// entry, as in [`expand_rules`].
pub(super) fn expand_beneath(rules: &[(PathBuf, String)]) -> Result<BTreeSet<PathBuf>, OrbitError> {
    let mut by_directory: BTreeMap<&Path, Vec<Regex>> = BTreeMap::new();
    for (directory, tail) in rules {
        by_directory
            .entry(directory)
            .or_default()
            .push(compile_rule_regex(tail)?);
    }
    let mut found = BTreeSet::new();
    for (directory, matchers) in by_directory {
        let root = match directory.canonicalize() {
            Ok(root) => root,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => {
                return Err(OrbitError::InvalidInput(format!(
                    "glob search root `{}` must resolve canonically: {error}",
                    directory.display()
                )));
            }
        };
        let mut candidates = Vec::new();
        walk_paths(&root, &mut candidates)?;
        for candidate in candidates {
            let relative = candidate.strip_prefix(&root).map_err(|error| {
                OrbitError::Execution(format!(
                    "glob candidate `{}` must remain beneath search root `{}`: {error}",
                    candidate.display(),
                    root.display()
                ))
            })?;
            let text = if relative.as_os_str().is_empty() {
                String::new()
            } else {
                format!("/{}", render_glob_path(relative))
            };
            if matchers.iter().any(|regex| regex.is_match(&text)) {
                found.insert(match match_target(&candidate)? {
                    MatchTarget::Resolved(target) => target,
                    MatchTarget::Dangling(_) => candidate,
                });
            }
        }
    }
    Ok(found)
}

/// Resolve a glob match. Only a symlink whose target is missing (`NotFound`
/// on resolution, with the link itself present) is dangling; every other
/// resolution failure still fails the expansion.
fn match_target(candidate: &Path) -> Result<MatchTarget, OrbitError> {
    let error = match candidate.canonicalize() {
        Ok(path) => return Ok(MatchTarget::Resolved(path)),
        Err(error) => error,
    };
    if error.kind() == std::io::ErrorKind::NotFound
        && std::fs::symlink_metadata(candidate).is_ok_and(|metadata| metadata.is_symlink())
        && let Ok(link) = std::fs::read_link(candidate)
    {
        return Ok(MatchTarget::Dangling(link));
    }
    Err(OrbitError::InvalidInput(format!(
        "denyModify match `{}` must exist and resolve canonically: {error}",
        candidate.display()
    )))
}

fn static_prefix(rule: &str) -> PathBuf {
    let rule = rule.strip_prefix('!').unwrap_or(rule);
    let wildcard = rule.find(['*', '?']).unwrap_or(rule.len());
    let literal = &rule[..wildcard];
    let boundary = literal.rfind('/').unwrap_or(0);
    let prefix = if wildcard == rule.len() {
        literal
    } else if boundary == 0 {
        "/"
    } else {
        &literal[..boundary]
    };
    PathBuf::from(prefix)
}

fn existing_ancestor(path: &Path) -> Result<PathBuf, OrbitError> {
    let mut current = path.to_path_buf();
    while !current.exists() {
        if !current.pop() {
            return Err(OrbitError::InvalidInput(format!(
                "linux-bwrap glob root `{}` has no existing ancestor",
                path.display()
            )));
        }
    }
    Ok(current)
}

/// `root` itself and everything beneath it, each path once.
pub(super) fn walk_paths(root: &Path, out: &mut Vec<PathBuf>) -> Result<(), OrbitError> {
    out.push(root.to_path_buf());
    walk_children(root, out)
}

/// Every path beneath `root` (not `root`), each once: a directory is pushed
/// by its parent's listing, never again when it is descended into.
fn walk_children(root: &Path, out: &mut Vec<PathBuf>) -> Result<(), OrbitError> {
    if !root.is_dir() {
        return Ok(());
    }
    let entries = std::fs::read_dir(root).map_err(|error| {
        OrbitError::Execution(format!(
            "read linux-bwrap glob root `{}`: {error}",
            root.display()
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            OrbitError::Execution(format!("read linux-bwrap glob entry: {error}"))
        })?;
        let path = entry.path();
        out.push(path.clone());
        if entry
            .file_type()
            .map_err(|error| {
                OrbitError::Execution(format!("inspect `{}`: {error}", path.display()))
            })?
            .is_dir()
        {
            walk_children(&path, out)?;
        }
    }
    Ok(())
}

/// `base` extended by `rest`. Joining an empty `rest` would add a trailing
/// slash, which names a different path to a matcher and cannot name a file.
pub(super) fn join_below(base: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(rest)
    }
}

pub(super) fn canonical_existing(path: &Path, label: &str) -> Result<PathBuf, OrbitError> {
    path.canonicalize().map_err(|error| {
        OrbitError::InvalidInput(format!(
            "{label} `{}` must exist and resolve canonically: {error}",
            path.display()
        ))
    })
}
