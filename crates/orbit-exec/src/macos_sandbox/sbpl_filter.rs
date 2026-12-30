use orbit_common::OrbitError;
use orbit_types::policy::{
    RUSTDOC_ENV_PAGES, WorkspaceWriteScope, dotenv_sidecar_glob, is_rustdoc_env_page,
};
use regex::{Regex, RegexBuilder};
use std::path::{Path, PathBuf};

/// What a rule ends in when it matches a path and everything beneath it.
const SUBTREE: &str = "/**";

/// A rule split at the directory above its first wildcard.
///
/// The two parts are read differently and are never joined back into one rule:
/// a `*` or a `?` in `prefix` is a character of a name, as it is when a link
/// resolves to a directory named with one, and only `tail` holds wildcards.
struct SplitRule<'a> {
    /// The literal directory, without a trailing `/`: empty for the root.
    prefix: String,
    /// The rest of the rule, without a trailing `/`: empty, or a `/` and what
    /// follows it from the first component with a wildcard.
    tail: &'a str,
}

impl<'a> SplitRule<'a> {
    /// Split `rule` and leave its prefix as it is spelled.
    ///
    /// A relative rule is refused rather than passed through: the kernel
    /// matches it against no absolute path, so a relative deny would deny
    /// nothing and a relative allow would allow nothing. Callers anchor rules
    /// before compiling.
    fn as_written(rule: &'a str) -> Result<Self, OrbitError> {
        if !rule.starts_with('/') {
            return Err(OrbitError::InvalidInput(format!(
                "macOS sandbox rule `{rule}` is not an absolute path; the profile was not built"
            )));
        }
        let rule = rule.trim_end_matches('/');
        let end = rule
            .find(['*', '?'])
            .and_then(|index| rule[..index].rfind('/'))
            .unwrap_or(rule.len());
        let (prefix, tail) = rule.split_at(end);
        Ok(Self {
            prefix: prefix.trim_end_matches('/').to_string(),
            tail,
        })
    }

    /// Split `rule` and resolve its prefix, because Seatbelt compares physical
    /// paths. The wildcards and their missing future matches stay in the
    /// emitted regex. On macOS this turns `/var/folders/**/.env` into a
    /// `/private/var/folders`-rooted deny even before `.env` exists.
    fn physical(rule: &'a str) -> Result<Self, OrbitError> {
        let mut split = Self::as_written(rule)?;
        if !split.prefix.is_empty() {
            let physical =
                orbit_common::fs::physical::physical_with_missing_tail(Path::new(&split.prefix));
            split.prefix = physical
                .display()
                .to_string()
                .trim_end_matches('/')
                .to_string();
        }
        Ok(split)
    }

    /// The deepest directory above the first wildcard, which for a rule that is
    /// a subpath is the path it names. Cutting at the wildcard itself would
    /// leave a partial component (`Key` for `Key*`) that no path under
    /// `Keychains` starts with.
    fn anchor(&self) -> &str {
        if self.prefix.is_empty() {
            "/"
        } else {
            &self.prefix
        }
    }

    /// Whether the rule matches exactly its anchor and what is beneath it.
    fn is_subpath(&self) -> bool {
        self.tail.is_empty() || self.tail == SUBTREE
    }

    fn filter(&self) -> String {
        if self.is_subpath() {
            format!("(subpath \"{}\")", sbpl_escape(self.anchor()))
        } else {
            format!("(regex \"{}\")", sbpl_escape(&self.regex()))
        }
    }

    /// The SBPL regex for a rule with a wildcard. One that ends in `/**`
    /// matches the path before it too, as `(subpath ...)` and the policy's own
    /// glob matcher do.
    ///
    /// L-0062: SBPL filters run on macOS, where default volumes resolve paths
    /// case-insensitively, so regex filters must follow that identity model.
    ///
    /// We express that case-insensitivity with per-letter character classes
    /// (`[Aa]`) rather than the Perl/PCRE inline flag `(?i)`. `sandbox-exec`'s
    /// SBPL regex engine does NOT support `(?i)`: it parses the `(?i)` token and
    /// then rejects the following `^` anchor with "unexpected ^ operator in
    /// middle of expression", failing the whole profile with exit 65 before the
    /// agent CLI starts (ORB-00372). Character classes are the SBPL-compatible
    /// way to fold case.
    fn regex(&self) -> String {
        let mut out = String::from("^");
        for c in self.prefix.chars() {
            push_regex_literal_case_insensitive(&mut out, c);
        }
        match self.tail.strip_suffix(SUBTREE) {
            Some(tail) => {
                push_glob(&mut out, tail);
                out.push_str("(/.*)?");
            }
            None => push_glob(&mut out, self.tail),
        }
        out.push('$');
        out
    }
}

pub(super) struct GlobDenyMatcher {
    regex: Regex,
    dotenv_sidecars: bool,
}

impl GlobDenyMatcher {
    pub(super) fn is_match(&self, path: &str) -> bool {
        self.regex.is_match(path)
            && !(self.dotenv_sidecars
                && is_rustdoc_env_page(path.rsplit('/').next().unwrap_or(path)))
    }
}

pub(crate) fn sbpl_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

pub(super) fn sbpl_filter_for_deny_rule(rule: &str) -> Result<String, OrbitError> {
    let Some(glob) = dotenv_sidecar_glob(rule) else {
        return Ok(SplitRule::physical(rule)?.filter());
    };
    let deny = SplitRule::physical(glob)?.filter();
    let mut pages = String::from("/(");
    for (index, name) in RUSTDOC_ENV_PAGES.iter().enumerate() {
        if index != 0 {
            pages.push('|');
        }
        for c in name.chars() {
            push_regex_literal_case_insensitive(&mut pages, c);
        }
    }
    pages.push_str(")$");
    Ok(format!(
        "(require-all {deny} (require-not (regex \"{}\")))",
        sbpl_escape(&pages)
    ))
}

pub(super) fn sbpl_filter_for_allow_rule(
    rule: &str,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<String, OrbitError> {
    let Some(scope) = scope.filter(|scope| scope.contains_rule(rule)) else {
        return Ok(SplitRule::physical(rule)?.filter());
    };
    let split = SplitRule::as_written(rule)?;
    let prefix = Path::new(split.anchor());
    let physical = orbit_common::fs::physical::resolve_symlinks(prefix)?;
    if !scope.allows_resolution(prefix, &physical) {
        return Err(OrbitError::PolicyDenied(format!(
            "workspace write grant `{}` does not retain its authorized physical path",
            prefix.display()
        )));
    }
    Ok(split.filter())
}

/// The physical directory every path an absolute `rule` matches sits at or
/// beneath, and whether that directory is itself matched. A literal or
/// trailing-`**` rule compiles to `(subpath ROOT)`, which matches `ROOT`; a
/// glob rule's regex matches only entries strictly below its literal prefix.
pub(super) fn rule_anchor(rule: &str) -> Result<(PathBuf, bool), OrbitError> {
    let split = SplitRule::physical(dotenv_sidecar_glob(rule).unwrap_or(rule))?;
    Ok((PathBuf::from(split.anchor()), split.is_subpath()))
}

/// The regex [`sbpl_filter_for_deny_rule`] emits for an absolute glob `rule`,
/// compiled for matching paths on disk, or `None` when the rule compiles to a
/// `(subpath ...)` clause instead. Matching here and in Seatbelt uses the same
/// pattern text, so both agree on which existing paths the deny reaches.
pub(super) fn glob_deny_matcher(rule: &str) -> Result<Option<GlobDenyMatcher>, OrbitError> {
    let stock_glob = dotenv_sidecar_glob(rule);
    let split = SplitRule::physical(stock_glob.unwrap_or(rule))?;
    if split.is_subpath() {
        return Ok(None);
    }
    let pattern = split.regex();
    // Match as Seatbelt does: its `.` matches a newline, which a name may hold,
    // and it folds the case of letters outside ASCII, which the pattern does
    // not spell out.
    RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .build()
        .map(|regex| {
            Some(GlobDenyMatcher {
                regex,
                dotenv_sidecars: stock_glob.is_some(),
            })
        })
        .map_err(|error| {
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
/// match paths under that prefix. Comparing against [`SplitRule::anchor`]
/// therefore answers the question for literal and trailing-`**` rules exactly, and
/// over-approximates for interior globs (`~/Library/*`), where the regex may
/// only match part of the subtree. Callers use this to decide whether a
/// credential path was denied, so over-approximating is the safe direction.
/// A relative rule reaches nothing: the compiler refuses the whole profile.
/// [ORB-10931]
pub(super) fn deny_rule_reaches_path(rule: &str, path: &Path) -> bool {
    SplitRule::physical(rule).is_ok_and(|split| {
        orbit_common::fs::physical::physical_with_missing_tail(path).starts_with(split.anchor())
    })
}

/// Emit the wildcard part of a rule into an SBPL regex.
///
/// It matches what the policy's own glob matcher does. A `**/` that is a whole
/// component is any number of complete directories. One that follows other text
/// in its component also takes the rest of that component's name, so `a**/b`
/// is `ab`, `a/b` and `ax/y/b`.
fn push_glob(out: &mut String, glob: &str) {
    let mut chars = glob.chars().peekable();
    let mut starts_component = true;
    while let Some(c) = chars.next() {
        let whole_component = std::mem::replace(&mut starts_component, c == '/');
        match c {
            '*' if chars.next_if_eq(&'*').is_some() => {
                if chars.next_if_eq(&'/').is_some() {
                    // Ordinary regex operators, supported by Seatbelt.
                    out.push_str(if whole_component {
                        "([^/]+/)*"
                    } else {
                        "(.*/)?"
                    });
                    starts_component = true;
                } else {
                    out.push_str(".*");
                }
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            c => push_regex_literal_case_insensitive(out, c),
        }
    }
}

/// Emit a single literal path character into an SBPL regex with macOS-style
/// case-insensitivity (L-0062). ASCII letters become a two-element character
/// class (`a` -> `[Aa]`) so the filter matches case-variant paths on
/// case-insensitive volumes; every other character is metachar-escaped exactly
/// as [`push_regex_escaped`] would. This deliberately avoids the `(?i)` inline
/// flag, which `sandbox-exec` rejects (see [`SplitRule::regex`]).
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
