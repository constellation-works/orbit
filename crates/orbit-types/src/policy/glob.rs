//! Glob-matching helpers shared by policy evaluation and artifact scopes.
//!
//! Originally lived as private helpers inside
//! [`crate::types::policy_def`]; promoted here so `orbit-store`'s
//! artifact stores can reuse the same matcher without taking a dependency
//! on `orbit-policy` (which the architecture diagram forbids). The original
//! call sites in `policy_def` now route through these public functions, so
//! existing behavior is unchanged.
//!
//! # Semantics
//! The grammar supports the three glob operators agents already see in
//! `denyRead`/`denyModify` rules and `fsProfile` patterns:
//! - `**` — any number of path segments (including zero).
//! - `*` — any sequence of non-separator characters.
//! - `?` — any single non-separator character.
//!
//! A newline is not a separator. `*`, `?`, and `**` match a newline inside a
//! path segment; only `/` bounds `*` and `?`.
//!
//! A NUL written in a rule matches nothing. The Linux sandbox matches each
//! byte of a path that is not part of UTF-8 text as one NUL, so only `*`,
//! `?` and `**` cover such a byte and no literal spells it.
//!
//! All inputs are normalized to forward-slash separators and stripped of
//! leading `./`. Paths that escape the workspace (`..`, `~`, absolute) are
//! rejected as `PolicyError::Invalid`.

use regex::{Regex, RegexBuilder};
use std::path::{Component, Path};

use super::PolicyError;

/// Longest normalized rule, in bytes, that [`validate_glob_rule`] accepts
/// without compiling it.
///
/// Every character outside the glob operators is escaped, so a translated rule
/// is always valid regex syntax; the only way [`compile_glob_regex`] can fail
/// is the compiled-size limit, and 512 bytes of the costliest operator
/// (`?`, a Unicode class) stay far below it.
const UNCOMPILED_VALIDATION_MAX_BYTES: usize = 512;

/// The pattern a NUL written in a rule translates to: a class that matches
/// nothing. No path holds a NUL, and a path matched with one in place of a
/// byte that is not UTF-8 text must not be named by any literal.
const MATCHES_NOTHING: &str = r"[^\s\S]";

/// Normalize a workspace-relative path for glob matching.
///
/// Trims whitespace, replaces backslashes with forward slashes, strips a
/// leading `./`, and rejects paths that try to escape the workspace
/// (`..`, `~`, absolute). Returns an empty string for the workspace root
/// (`.`).
///
/// [ORB-10009] The result is rebuilt from the path's normal components, so
/// redundant separators collapse to a canonical spelling: `a/./b`, `a//b`,
/// and `a/b/` all normalize to `a/b`. Without this, a deny rule such as
/// `secret/key.txt` could be dodged by spelling the same file
/// `secret/./key.txt` while a broad allow rule (`**`) still matched.
pub fn normalize_glob_path(path: &str) -> Result<String, PolicyError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(PolicyError::Invalid(
            "filesystem path must not be empty".to_string(),
        ));
    }

    let mut normalized = trimmed.replace('\\', "/");
    while let Some(stripped) = normalized.strip_prefix("./") {
        normalized = stripped.to_string();
    }
    if normalized == "." {
        normalized.clear();
    }
    if normalized == "~"
        || normalized.starts_with("~/")
        || normalized.starts_with("../")
        || normalized == ".."
    {
        return Err(PolicyError::Invalid(format!(
            "filesystem path `{path}` must stay inside the workspace root"
        )));
    }

    let path_ref = Path::new(&normalized);
    if path_ref.is_absolute() {
        return Err(PolicyError::Invalid(format!(
            "filesystem path `{path}` must stay inside the workspace root"
        )));
    }

    for component in path_ref.components() {
        match component {
            Component::CurDir | Component::Normal(_) => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PolicyError::Invalid(format!(
                    "filesystem path `{path}` must stay inside the workspace root"
                )));
            }
        }
    }

    // [ORB-10009] Canonical spelling: drop `.` segments, duplicate and
    // trailing separators, so rule matching cannot be dodged by an
    // equivalent-but-differently-spelled path.
    Ok(join_normal_components(path_ref))
}

/// Rebuild a validated relative path from its `Normal` components, dropping
/// `.` segments and redundant separators. The input must already be checked
/// for `..` / root / prefix components. [ORB-10009]
pub fn join_normal_components(path: &Path) -> String {
    let mut rebuilt = String::new();
    for component in path.components() {
        if let Component::Normal(part) = component {
            if !rebuilt.is_empty() {
                rebuilt.push('/');
            }
            rebuilt.push_str(&part.to_string_lossy());
        }
    }
    rebuilt
}

/// Test whether `rule` (a glob pattern) matches `path` (already normalized
/// via [`normalize_glob_path`]).
pub fn match_glob(rule: &str, path: &str) -> Result<bool, PolicyError> {
    let regex = compile_glob_regex(rule).map_err(|error| {
        PolicyError::Invalid(format!("invalid filesystem glob `{rule}`: {error}"))
    })?;
    Ok(regex.is_match(path))
}

/// Compile a glob pattern into an anchored regex.
///
/// Exposed as a building block for callers that want to cache compiled
/// regexes across many path checks (e.g. evaluating a single rule against
/// hundreds of candidate paths in a hot path).
pub fn compile_glob_regex(rule: &str) -> Result<Regex, regex::Error> {
    if rule == "." {
        return compile_filesystem_regex(r"^$");
    }

    if let Some(prefix) = rule.strip_suffix("/**") {
        if prefix.is_empty() {
            return compile_filesystem_regex(r"^.*$");
        }
        // Route the prefix through the same segment-aware translation as the
        // general path below. Escaping the whole prefix would turn any `*`/`?`
        // in it into a literal, so `**/secrets/**` would compile to
        // `^\*\*/secrets(?:/.*)?$` and match nothing — silently voiding a deny
        // rule (H1). Translating instead yields `^(?:.*/)?secrets(?:/.*)?$`.
        let body = translate_glob_body(prefix);
        return compile_filesystem_regex(&format!("^{body}(?:/.*)?$"));
    }

    let body = translate_glob_body(rule);
    compile_filesystem_regex(&format!("^{body}$"))
}

/// Whether `rule` (already normalized, `!` prefix removed) is a glob
/// [`compile_glob_regex`] accepts.
///
/// Policy validation runs on every runtime open and only needs the answer, but
/// building a regex for it costs more than the rest of a short command
/// (dozens of rules across the default policy, each validated more than once).
/// Rules up to [`UNCOMPILED_VALIDATION_MAX_BYTES`] cannot fail, so only longer
/// ones are compiled.
pub(crate) fn validate_glob_rule(rule: &str) -> Result<(), regex::Error> {
    if rule.len() <= UNCOMPILED_VALIDATION_MAX_BYTES {
        return Ok(());
    }
    compile_glob_regex(rule).map(drop)
}

/// Translate a glob pattern into an *unanchored* regex body, honoring the
/// segment-aware operators (`**/`, `**`, `*`, `?`), translating a NUL to a
/// class that matches nothing and escaping every other character. Callers
/// wrap the result in anchors (`^`…`$`) and any suffix.
fn translate_glob_body(rule: &str) -> String {
    let chars: Vec<char> = rule.chars().collect();
    let mut index = 0usize;
    let mut pattern = String::new();
    while index < chars.len() {
        if chars[index] == '*' {
            if index + 2 < chars.len() && chars[index + 1] == '*' && chars[index + 2] == '/' {
                pattern.push_str("(?:.*/)?");
                index += 3;
                continue;
            }
            if index + 1 < chars.len() && chars[index + 1] == '*' {
                pattern.push_str(".*");
                index += 2;
                continue;
            }
            pattern.push_str("[^/]*");
            index += 1;
            continue;
        }

        if chars[index] == '?' {
            pattern.push_str("[^/]");
            index += 1;
            continue;
        }

        if chars[index] == '\0' {
            pattern.push_str(MATCHES_NOTHING);
            index += 1;
            continue;
        }

        pattern.push_str(&regex::escape(&chars[index].to_string()));
        index += 1;
    }
    pattern
}

fn compile_filesystem_regex(pattern: &str) -> Result<Regex, regex::Error> {
    // L-0062: Match policy globs using the target filesystem's case identity.
    // `**` compiles to `.*`. Rust's `.` does not match `\n` unless asked, while
    // `*` and `?` compile to `[^/]` and already do. A newline is not a separator.
    RegexBuilder::new(pattern)
        .case_insensitive(filesystem_globs_are_case_insensitive())
        .dot_matches_new_line(true)
        .build()
}

fn filesystem_globs_are_case_insensitive() -> bool {
    cfg!(any(target_os = "macos", windows))
}
