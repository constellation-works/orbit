use orbit_common::OrbitError;
use orbit_types::policy::WorkspaceWriteScope;
use regex::Regex;
use std::path::{Path, PathBuf};

pub(crate) fn sbpl_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

pub(super) fn sbpl_filter_for_deny_rule(rule: &str) -> Result<String, OrbitError> {
    let rule = physical_rule(rule)?;
    Ok(if rule_can_use_subpath(&rule) {
        let path = subpath_root(&rule);
        format!("(subpath \"{}\")", sbpl_escape(&path))
    } else {
        let regex = glob_rule_to_regex(&rule);
        format!("(regex \"{}\")", sbpl_escape(&regex))
    })
}

pub(super) fn sbpl_filter_for_allow_rule(
    rule: &str,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<String, OrbitError> {
    let rule = match scope.filter(|scope| scope.contains_rule(rule)) {
        Some(scope) => {
            let prefix_end = rule_prefix_end(rule);
            let prefix = if prefix_end == 0 {
                Path::new("/")
            } else {
                Path::new(&rule[..prefix_end])
            };
            let physical = orbit_common::fs::physical::resolve_symlinks(prefix)?;
            if !scope.allows_resolution(prefix, &physical) {
                return Err(OrbitError::PolicyDenied(format!(
                    "workspace write grant `{}` does not retain its authorized physical path",
                    prefix.display()
                )));
            }
            rule.to_string()
        }
        None => physical_rule(rule)?,
    };
    Ok(if rule_can_use_subpath(&rule) {
        let path = subpath_root(&rule);
        format!("(subpath \"{}\")", sbpl_escape(&path))
    } else {
        let regex = glob_rule_to_regex(&rule);
        format!("(regex \"{}\")", sbpl_escape(&regex))
    })
}

/// The physical directory every path an absolute `rule` matches sits at or
/// beneath, and whether that directory is itself matched. A literal or
/// trailing-`**` rule compiles to `(subpath ROOT)`, which matches `ROOT`; a
/// glob rule's regex matches only entries strictly below its literal prefix.
pub(super) fn rule_anchor(rule: &str) -> Result<(PathBuf, bool), OrbitError> {
    let rule = physical_rule(rule)?;
    Ok((
        PathBuf::from(subpath_root(&rule)),
        rule_can_use_subpath(&rule),
    ))
}

/// The regex [`sbpl_filter_for_deny_rule`] emits for an absolute glob `rule`,
/// compiled for matching paths on disk, or `None` when the rule compiles to a
/// `(subpath ...)` clause instead. Matching here and in Seatbelt uses the same
/// pattern text, so both agree on which existing paths the deny reaches.
pub(super) fn glob_deny_matcher(rule: &str) -> Result<Option<Regex>, OrbitError> {
    let rule = physical_rule(rule)?;
    if rule_can_use_subpath(&rule) {
        return Ok(None);
    }
    let pattern = glob_rule_to_regex(&rule);
    Regex::new(&pattern).map(Some).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "macOS sandbox glob `{rule}` compiled to an invalid regex `{pattern}`: {error}"
        ))
    })
}

/// Whether the deny clause compiled from `rule` reaches `path` itself — that
/// is, whether the rule denies `path` or an ancestor directory of it.
///
/// Both clause shapes [`sbpl_filter_for_deny_rule`] can emit are bounded above
/// by the rule's longest non-glob prefix: `(subpath ROOT)` matches exactly
/// `ROOT` and below, and a `(regex ...)` built from the same rule can only
/// match paths under that prefix. Comparing against [`subpath_root`] therefore
/// answers the question for literal and trailing-`**` rules exactly, and
/// over-approximates for interior globs (`~/Library/*`), where the regex may
/// only match part of the subtree. Callers use this to decide whether a
/// credential path was denied, so over-approximating is the safe direction.
/// A relative rule reaches nothing: the compiler refuses the whole profile.
/// [ORB-10931]
pub(super) fn deny_rule_reaches_path(rule: &str, path: &Path) -> bool {
    physical_rule(rule).is_ok_and(|rule| {
        crate::path_identity::physical_with_missing_tail(path).starts_with(subpath_root(&rule))
    })
}

/// Seatbelt compares physical paths. Resolve only the literal directory above
/// the first wildcard: the wildcard and its missing future matches must stay
/// in the emitted regex. On macOS this turns `/var/folders/**/.env` into a
/// `/private/var/folders`-rooted deny even before `.env` exists.
///
/// A relative rule is refused rather than passed through: the kernel matches
/// it against no absolute path, so a relative deny would deny nothing and a
/// relative allow would allow nothing. Callers anchor rules before compiling.
fn physical_rule(rule: &str) -> Result<String, OrbitError> {
    if !rule.starts_with('/') {
        return Err(OrbitError::InvalidInput(format!(
            "macOS sandbox rule `{rule}` is not an absolute path; the profile was not built"
        )));
    }
    let prefix_end = rule_prefix_end(rule);
    if prefix_end == 0 {
        return Ok(rule.to_string());
    }
    let physical = crate::path_identity::physical_with_missing_tail(Path::new(&rule[..prefix_end]));
    Ok(format!("{}{}", physical.display(), &rule[prefix_end..]))
}

fn rule_prefix_end(rule: &str) -> usize {
    rule.find(['*', '?'])
        .and_then(|index| rule[..index].rfind('/'))
        .unwrap_or(rule.len())
}

fn rule_can_use_subpath(rule: &str) -> bool {
    let trimmed = rule.trim_end_matches('/');
    if !contains_glob(trimmed) {
        return true;
    }
    let Some(prefix) = trimmed.strip_suffix("/**") else {
        return false;
    };
    !contains_glob(prefix)
}

fn contains_glob(value: &str) -> bool {
    value.contains('*') || value.contains('?')
}

fn glob_rule_to_regex(rule: &str) -> String {
    // L-0062: SBPL filters run on macOS, where default volumes resolve paths
    // case-insensitively, so regex filters must follow that identity model.
    //
    // We express that case-insensitivity with per-letter character classes
    // (`[Aa]`) rather than the Perl/PCRE inline flag `(?i)`. `sandbox-exec`'s
    // SBPL regex engine does NOT support `(?i)`: it parses the `(?i)` token and
    // then rejects the following `^` anchor with "unexpected ^ operator in
    // middle of expression", failing the whole profile with exit 65 before the
    // agent CLI starts (ORB-00372). Character classes are the SBPL-compatible
    // way to fold case.
    let mut out = String::from("^");
    let chars: Vec<char> = rule.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' if chars.get(i + 1) == Some(&'*') => {
                if chars.get(i + 2) == Some(&'/') {
                    // Zero or more complete directory components, using
                    // ordinary regex operators supported by Seatbelt.
                    out.push_str("([^/]+/)*");
                    i += 3;
                } else {
                    out.push_str(".*");
                    i += 2;
                }
            }
            '*' => {
                out.push_str("[^/]*");
                i += 1;
            }
            '?' => {
                out.push_str("[^/]");
                i += 1;
            }
            c => {
                push_regex_literal_case_insensitive(&mut out, c);
                i += 1;
            }
        }
    }
    out.push('$');
    out
}

/// Emit a single literal path character into an SBPL regex with macOS-style
/// case-insensitivity (L-0062). ASCII letters become a two-element character
/// class (`a` -> `[Aa]`) so the filter matches case-variant paths on
/// case-insensitive volumes; every other character is metachar-escaped exactly
/// as [`push_regex_escaped`] would. This deliberately avoids the `(?i)` inline
/// flag, which `sandbox-exec` rejects (see [`glob_rule_to_regex`]).
fn push_regex_literal_case_insensitive(out: &mut String, c: char) {
    if c.is_ascii_alphabetic() {
        out.push('[');
        out.push(c.to_ascii_uppercase());
        out.push(c.to_ascii_lowercase());
        out.push(']');
    } else {
        push_regex_escaped(out, c);
    }
}

pub(super) fn push_regex_escaped(out: &mut String, c: char) {
    if matches!(
        c,
        '.' | '*' | '?' | '+' | '(' | ')' | '|' | '^' | '$' | '{' | '}' | '[' | ']' | '\\'
    ) {
        out.push('\\');
    }
    out.push(c);
}

pub(super) fn push_regex_escaped_str(out: &mut String, value: &str) {
    for c in value.chars() {
        push_regex_escaped(out, c);
    }
}

/// Strip glob suffixes from a rule so it can be used as a `subpath` root.
/// `subpath` matches a directory and everything beneath, so `**` wildcards
/// are redundant and `*` segments cannot be expressed in SBPL — we collapse
/// them to the deepest directory above the first glob. Cutting at the glob
/// itself would leave a partial component (`Key` for `Key*`) that no path
/// under `Keychains` starts with.
fn subpath_root(rule: &str) -> String {
    let trimmed = rule.trim_end_matches('/');
    let trimmed = trimmed.trim_end_matches("/**");
    if let Some(idx) = trimmed.find(['*', '?']) {
        let prefix = &trimmed[..idx];
        let prefix = prefix.rfind('/').map_or("", |slash| &prefix[..slash]);
        if prefix.is_empty() {
            "/".to_string()
        } else {
            prefix.to_string()
        }
    } else if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}
