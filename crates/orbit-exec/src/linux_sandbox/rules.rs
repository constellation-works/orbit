use cw_sandbox::rule::{Glob, Matches, expand_each};
use orbit_common::OrbitError;
use orbit_types::policy::{ResolvedFsProfile, WorkspaceWriteScope, render_glob_path};
use std::collections::BTreeSet;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::sandbox_error::{expansion_error, sandbox_error};

pub(super) fn positive_mount_roots(
    profile: &ResolvedFsProfile,
    expanded: &Matches<'_>,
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
    expanded: &Matches<'_>,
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
    let matcher = scoped
        .map(|_| Glob::new(rule).map_err(sandbox_error))
        .transpose()?;
    for entry in matches {
        let Some(path) = entry.target.resolved() else {
            continue;
        };
        if let Some(scope) = scoped {
            validate_write_resolution(scope, &entry.entry, path)?;
            if matcher.as_ref().is_some_and(|glob| !glob.matches(path)) {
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

pub(super) fn overlaps_writable_root(
    profile: &ResolvedFsProfile,
    rule: &str,
    roots: &[PathBuf],
) -> bool {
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
            let rendered = render_glob_path(root);
            return Glob::new(rule).map_or(true, |glob| {
                glob.matches(root) && profile.deny_rule_matches_path(rule, &rendered, false)
            });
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

/// Every existing path matched by each of `rules`, keyed by rule, from one
/// walk per search root.
///
/// The shipped default policy carries four non-subtree denies (`**/.env` and
/// friends) whose prefix is the workspace root, and an argv compile plus the
/// post-run guard need them before and after every sandboxed invocation; a
/// walk per rule would traverse the whole workspace a dozen times per step.
pub(super) fn expand_each_rule<'a>(
    profile: &ResolvedFsProfile,
    rules: impl IntoIterator<Item = (&'a str, bool)>,
) -> Result<Matches<'a>, OrbitError> {
    let rules: Vec<_> = rules.into_iter().collect();
    let mut expanded = expand_each(rules.iter().map(|(body, _)| *body)).map_err(expansion_error)?;
    for (body, negated) in rules {
        if !negated || !profile.rule_skips_rustdoc_env_pages(body) {
            continue;
        }
        if let Some(matches) = expanded.get_mut(body) {
            matches.retain(|entry| {
                let plain_file = entry.entry.symlink_metadata().is_ok_and(|metadata| {
                    #[cfg(unix)]
                    {
                        metadata.is_file() && metadata.nlink() == 1
                    }
                    #[cfg(not(unix))]
                    {
                        metadata.is_file()
                    }
                });
                // A link, directory, or hardlinked file keeps its target
                // protected. The rustdoc exemption covers only a plain regular
                // file matching one of the exact listed basenames.
                entry.target.resolved() != Some(entry.entry.as_path())
                    || !plain_file
                    || profile.deny_rule_matches_path(body, &render_glob_path(&entry.entry), false)
            });
        }
    }
    Ok(expanded)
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
