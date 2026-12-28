//! Generic comparison of complete diagnostics when no failure identities exist.

use orbit_common::security::release::sha256_hex;
use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

use super::failure::normalize_output;

/// The line a failed run's captured output ends with, naming the `PATH` it
/// ran under so a missing tool can be diagnosed.
pub(super) const VALIDATION_PATH_LINE: &str = "Required validation PATH=";

/// The prefix of the live progress lines `scripts/ci/ci-guardrails.sh` writes
/// to stderr while its guard pool runs.
const GUARD_PROGRESS_PREFIX: &str = "ci-guardrails-progress: ";

/// Hash complete, normalized diagnostic lines. Keep this separate from parsed
/// failures: a fingerprint can establish a hold, never test-only known red.
pub(super) fn diagnostic_fingerprint(output: &str, root: &Path) -> Option<String> {
    let mut lines = normalized_lines(output, root)?;
    if lines.is_empty() {
        return None;
    }
    lines.sort_unstable();
    Some(format!(
        "diagnostic fingerprint sha256:{}",
        sha256_hex(lines.join("\n").as_bytes())
    ))
}

/// Whether `line` is a live progress line of the guard pool: `still running:
/// <names>`, `<name> finished in <seconds> s` or `<name> exited without
/// signaling completion`. Its names and ticks follow scheduling, not the code
/// under check, and it is not a guard's own output.
pub(super) fn is_guard_progress(line: &str) -> bool {
    let Some(body) = line.strip_prefix(GUARD_PROGRESS_PREFIX) else {
        return false;
    };
    if let Some(names) = body.strip_prefix("still running:") {
        return !names.trim().is_empty();
    }
    if let Some(name) = body.strip_suffix(" exited without signaling completion") {
        return is_guard_name(name);
    }
    body.rsplit_once(" finished in ")
        .and_then(|(name, timing)| Some((name, timing.strip_suffix(" s")?)))
        .is_some_and(|(name, seconds)| {
            is_guard_name(name)
                && !seconds.is_empty()
                && seconds.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// A guard's name is one word, as `scripts/ci/ci-guardrails.sh` prints it.
fn is_guard_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(' ')
}

/// Output lines with ANSI codes, whitespace runs, workspace and temporary
/// paths, build progress, guard progress and elapsed times normalized away, in
/// output order. `None` when the output marks an omission (so it is incomplete)
/// or the patterns are unavailable.
pub(super) fn normalized_lines(output: &str, root: &Path) -> Option<Vec<String>> {
    static PATTERNS: OnceLock<Option<[Regex; 4]>> = OnceLock::new();
    let [temporary, elapsed, progress, omission] = PATTERNS
        .get_or_init(|| {
            Some([
                Regex::new(concat!(
                    r#"(?:/private)?/(?:tmp|var/tmp)/[^\s"'`():,;]+|"#,
                    r#"(?:/private)?/var/folders/[^/\s]+/[^/\s]+/T/[^\s"'`():,;]+"#,
                ))
                .ok()?,
                Regex::new(r"\b(?:\d+h)?(?:\d+m)?\d+(?:\.\d+)?\s*(?:ns|us|µs|ms|s)\b").ok()?,
                // Cargo's own build progress, matched on its whole shape so a
                // diagnostic that merely starts with `Checking` still counts.
                // Whether a progress line appears depends on the target
                // directory's cache state, not on the code: the same warning
                // on a cold and a warm build must hash equal.
                Regex::new(concat!(
                    r"^(?:(?:Checking|Compiling|Documenting|Fresh) \S+ v\d+\.\d+\.\d+\S*",
                    r"(?: \(.+\))?|Blocking waiting for file lock on .+",
                    r"|Finished (?:`[^`]+` profile|\S+) \[[^\]]*\] target\(s\)(?: in .+)?)$",
                ))
                .ok()?,
                Regex::new(concat!(
                    r"^\[(?:stdout|stderr) truncated: ",
                    r"(?:kept \d+\+\d+ of \d+ bytes, \d+ omitted",
                    r"|selected \d+ of \d+ nextest failure blocks",
                    r"|\d+ bytes omitted)\]$",
                ))
                .ok()?,
            ])
        })
        .as_ref()?;
    if output.lines().any(|line| omission.is_match(line)) {
        return None;
    }
    let canonical = std::fs::canonicalize(root)
        .ok()
        .map(|path| path.to_string_lossy().into_owned());
    let root = root.to_string_lossy();
    let mut lines = Vec::new();
    for line in output.lines() {
        let line = normalize_output(line);
        if line.starts_with(VALIDATION_PATH_LINE)
            || line.starts_with("PATH=")
            || progress.is_match(&line)
            || is_guard_progress(&line)
        {
            continue;
        }
        let mut line = line.replace(root.as_ref(), "<workspace>");
        if let Some(canonical) = &canonical {
            line = line.replace(canonical, "<workspace>");
        }
        let line = temporary.replace_all(&line, "<temp>");
        let line = elapsed.replace_all(&line, "");
        let line = normalize_output(&line);
        if !line.is_empty() {
            lines.push(line);
        }
    }
    Some(lines)
}
