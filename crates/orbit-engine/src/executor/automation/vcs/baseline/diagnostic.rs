//! Generic comparison of complete diagnostics when no failure identities exist.

use orbit_common::security::release::sha256_hex;
use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

use super::super::base::claim::normalize_output;
use super::super::required::command::VALIDATION_PATH_LINE;

/// The index checker reports this particular failure entirely on stderr. Only
/// recognize its complete, unambiguous guard record; other named guard
/// failures remain inconclusive.
pub(in crate::executor::automation::vcs) fn guard_fingerprint(
    command: &str,
    stdout: &str,
    stderr: &str,
) -> Option<String> {
    if command.trim() != "make ci-guards" {
        return None;
    }
    const DETAIL: &str =
        "error: docs/design/FEATURES.md is stale; run scripts/generate-doc-indexes.sh";
    const FAILURE: &str = "ci-guardrails: FAILED generate-doc-indexes.sh (exit 1)";
    let combined = format!("{stdout}\n{stderr}");
    if combined.to_ascii_lowercase().contains("truncated")
        || stdout.lines().any(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("error:") || lower.contains("failed")
        })
    {
        return None;
    }
    let mut state = 0;
    for line in stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if line == DETAIL {
            if state != 0 {
                return None;
            }
            state = 1;
        } else if line == FAILURE {
            if state != 2 {
                return None;
            }
            state = 3;
        } else if line.starts_with("ci-guardrails: ") && line.ends_with(" s") {
            // Per-guard timing is not failure detail.
            if state == 1 {
                let time = line
                    .strip_prefix("ci-guardrails: generate-doc-indexes.sh ")?
                    .strip_suffix(" s")?;
                if time.is_empty() || !time.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    return None;
                }
                state = 2;
            } else if state == 2 {
                return None;
            }
        } else if line.starts_with("make: *** ") && line.ends_with(" Error 1") {
            // Make's wrapper reports the guardrail script's status.
            if state != 3 {
                return None;
            }
        } else {
            let phase = line.strip_prefix("ci-guardrails-phase: ")?;
            let (name, rest) = phase.split_once(" wall_seconds=")?;
            let seconds = rest.strip_suffix(" exit=1")?;
            if state != 3
                || !matches!(name, "guard-pool" | "repository-guards")
                || seconds.is_empty()
                || !seconds.chars().all(|c| c.is_ascii_digit())
            {
                return None;
            }
        }
    }
    (state == 3).then(|| {
        format!(
            "diagnostic fingerprint sha256:{}",
            sha256_hex(format!("{DETAIL}\n{FAILURE}").as_bytes())
        )
    })
}

/// Hash complete, normalized diagnostic lines. Keep this separate from parsed
/// failures: a fingerprint can establish a hold, never test-only known red.
pub(in super::super) fn diagnostic_fingerprint(output: &str, root: &Path) -> Option<String> {
    static PATTERNS: OnceLock<Option<[Regex; 4]>> = OnceLock::new();
    let [temporary, elapsed, progress, omission] = PATTERNS
        .get_or_init(|| {
            Some([
                Regex::new(r#"(?:/private)?/(?:tmp|var/tmp)/[^\s"'`():,;]+|(?:/private)?/var/folders/[^/\s]+/[^/\s]+/T/[^\s"'`():,;]+"#).ok()?,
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
    if lines.is_empty() {
        return None;
    }
    lines.sort_unstable();
    Some(format!(
        "diagnostic fingerprint sha256:{}",
        sha256_hex(lines.join("\n").as_bytes())
    ))
}
