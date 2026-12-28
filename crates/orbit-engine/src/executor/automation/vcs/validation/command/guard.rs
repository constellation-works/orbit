//! Named-guard failures of `make ci-guards`: which guards failed and each
//! one's own diagnostic lines, comparable between candidate and base.
//!
//! `scripts/ci/ci-guardrails.sh` mirrors failed guard stdout to stderr, prints its
//! captured stderr, then that
//! guard's timing line (`ci-guardrails: <guard> <seconds> s`), then, for a
//! failing guard, `ci-guardrails: FAILED <guard> (exit N)`. Guards are printed
//! one after another, so the stderr lines before a guard's timing line are
//! that guard's own output. Stdout itself carries no guard markers. A failed
//! guard's stdout is mirrored there before the timing line, so those lines
//! are that guard's diagnostics. An `error:` or `failed` line that no failed
//! guard owns stays unattributable. The pool's live `ci-guardrails-progress:`
//! lines are not guard output and are skipped wherever they arrive.

use orbit_common::security::release::sha256_hex;
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use super::diagnostic::{is_guard_progress, normalized_lines};

/// The command whose named guards are compared.
const COMMAND: &str = "make ci-guards";

/// The prefix of the line that names a guard that exited nonzero.
const FAILED_PREFIX: &str = "ci-guardrails: FAILED ";

/// One guard that exited nonzero and the stderr it printed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FailedGuard {
    name: String,
    exit: u32,
    /// The guard's own nonblank stderr lines, before normalization.
    lines: Vec<String>,
}

/// The failed guards of a `make ci-guards` run, in output order.
///
/// `None` unless the command is `make ci-guards` and its output names at least
/// one failed guard. `complete` is false when part of the output cannot be
/// attributed to a guard or marks an omission, so a comparison on it would
/// rest on missing evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GuardReport {
    failed: Vec<FailedGuard>,
    complete: bool,
}

impl GuardReport {
    /// Parse the complete streams of one `make ci-guards` run.
    pub(super) fn parse(command: &str, stdout: &str, stderr: &str) -> Option<Self> {
        if command.trim() != COMMAND {
            return None;
        }
        // A truncation marker here means these streams already dropped bytes.
        // The validation log's own markers are inserted later, after the
        // fingerprint is taken from the complete streams.
        let mut complete = !stdout
            .lines()
            .chain(stderr.lines())
            .any(is_stream_truncation_marker);
        let mut failed: Vec<FailedGuard> = Vec::new();
        // Lines since the last guard boundary, and the guard that boundary
        // closed with its lines, until its FAILED line (if any) arrives.
        let mut pending: Vec<String> = Vec::new();
        let mut closed: Option<(String, Vec<String>)> = None;
        for line in stderr
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            if let Some(rest) = line.strip_prefix(FAILED_PREFIX) {
                let parsed = rest
                    .strip_suffix(')')
                    .and_then(|rest| rest.rsplit_once(" (exit "))
                    .and_then(|(name, exit)| Some((name, exit.parse::<u32>().ok()?)));
                match (parsed, closed.take()) {
                    (Some((name, exit)), Some((closed_name, lines))) if name == closed_name => {
                        failed.push(FailedGuard {
                            name: name.to_string(),
                            exit,
                            lines,
                        });
                    }
                    _ => complete = false,
                }
            } else if let Some(name) = timing_guard(line) {
                // An earlier closed guard with no FAILED line succeeded; its
                // output is not evidence.
                closed = Some((name.to_string(), std::mem::take(&mut pending)));
            } else if is_make_wrapper(line) || is_phase_record(line) || is_guard_progress(line) {
                // The wrapper, the phase summary and the pool's progress carry
                // exit statuses, wall times and scheduling state only.
            } else {
                pending.push(line.to_string());
            }
        }
        // Lines after the last boundary belong to no complete guard record.
        if !pending.is_empty() || stdout_names_unattributed_failure(stdout, &failed) {
            complete = false;
        }
        if failed.is_empty() {
            return None;
        }
        Some(Self { failed, complete })
    }

    /// Whether stderr contains a named failed-guard record, even if the rest
    /// of that guard's output is too incomplete to parse.
    pub(super) fn has_failed_marker(command: &str, stderr: &str) -> bool {
        command.trim() == COMMAND
            && stderr
                .lines()
                .map(str::trim)
                .any(|line| line.starts_with(FAILED_PREFIX))
    }

    /// Comparable identity, or `None` when the evidence is incomplete: a
    /// repeated guard name, a failed guard with no diagnostic, truncated or
    /// unattributable output.
    pub(super) fn fingerprint(&self, root: &Path) -> Option<String> {
        if !self.complete {
            return None;
        }
        let mut guards = Vec::new();
        for guard in &self.failed {
            let mut lines = normalized_lines(&guard.lines.join("\n"), root)?;
            if lines.is_empty() {
                return None;
            }
            lines.sort_unstable();
            guards.push((guard.name.as_str(), guard.exit, lines));
        }
        guards.sort();
        if guards.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return None;
        }
        let mut material = String::from("named guards\n");
        for (name, exit, lines) in &guards {
            material.push_str(&format!("guard {name} exit {exit}\n"));
            for line in lines {
                material.push_str(line);
                material.push('\n');
            }
        }
        Some(format!(
            "diagnostic fingerprint sha256:{}",
            sha256_hex(material.as_bytes())
        ))
    }

    /// Each failed guard with one diagnostic line, for the step error: see
    /// `shown_diagnostic`.
    pub(super) fn describe(&self) -> String {
        const SHOWN: usize = 8;
        let mut parts: Vec<String> = self
            .failed
            .iter()
            .take(SHOWN)
            .map(|guard| match shown_diagnostic(&guard.lines) {
                Some(line) => format!("{} (exit {}): {line}", guard.name, guard.exit),
                None => format!("{} (exit {}): no diagnostic line", guard.name, guard.exit),
            })
            .collect();
        if self.failed.len() > SHOWN {
            parts.push(format!("and {} more", self.failed.len() - SHOWN));
        }
        format!("failed guards: {}", parts.join("; "))
    }
}

/// Stdout has no guard boundary. `ci-guardrails.sh` mirrors a failed guard's
/// stdout onto stderr before its timing line, so a line that already belongs
/// to that guard is attributed. Any other stdout line that names an error is
/// evidence the fingerprint would drop, and the report stays incomplete.
fn stdout_names_unattributed_failure(stdout: &str, failed: &[FailedGuard]) -> bool {
    let capacity = failed.iter().map(|guard| guard.lines.len()).sum();
    let mut attributed = HashSet::with_capacity(capacity);
    for guard in failed {
        attributed.extend(guard.lines.iter().map(String::as_str));
    }
    stdout.lines().map(str::trim).any(|line| {
        if line.is_empty() {
            return false;
        }
        let lower = line.to_ascii_lowercase();
        (lower.contains("error:") || lower.contains("failed")) && !attributed.contains(line)
    })
}

/// The diagnostic line the step error shows for one failed guard. A
/// `canon check: FAIL:` line comes first: `docs/standards/check.sh` prints
/// every finding, including those its `canon.baseline` allows, before the
/// comparison, so the first line is not necessarily the failure. Otherwise
/// the first non-advisory line, and the first line when every line is advisory.
fn shown_diagnostic(lines: &[String]) -> Option<&String> {
    lines
        .iter()
        .find(|line| is_canon_failure(line))
        .or_else(|| lines.iter().find(|line| !is_advisory_diagnostic(line)))
        .or_else(|| lines.first())
}

/// A `canon check: FAIL:` line names a failure `docs/standards/check.sh`
/// reports: a finding with no baseline entry or over its baseline allowance,
/// or a vendored-standards integrity failure (a checksum, lock or managed-block
/// mismatch, or an unlisted file), which it reports before any baseline check.
fn is_canon_failure(line: &str) -> bool {
    line.trim_start()
        .to_ascii_lowercase()
        .starts_with("canon check: fail:")
}

/// Advisory diagnostics carry no failure: a leading `warning:` or
/// `canon check: notice:` line precedes the fatal finding.
fn is_advisory_diagnostic(line: &str) -> bool {
    let lowered = line.trim_start().to_ascii_lowercase();
    lowered.starts_with("warning:") || lowered.starts_with("canon check: notice:")
}

/// A genuine stream truncation marker, with the same shape
/// `diagnostic.rs` treats as omitted evidence. Incidental `truncated`
/// prose in otherwise complete output does not count.
fn is_stream_truncation_marker(line: &str) -> bool {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    let pattern = PATTERN
        .get_or_init(|| {
            Regex::new(concat!(
                r"^\[(?:stdout|stderr) truncated: ",
                r"(?:kept \d+\+\d+ of \d+ bytes, \d+ omitted",
                r"|selected \d+ of \d+ nextest failure blocks",
                r"|\d+ bytes omitted)\]$",
            ))
            .ok()
        })
        .as_ref();
    match pattern {
        Some(pattern) => pattern.is_match(line.trim()),
        None => line.trim().contains("truncated"),
    }
}

/// The guard a `ci-guardrails: <guard> <seconds> s` timing line names.
fn timing_guard(line: &str) -> Option<&str> {
    let (name, seconds) = line
        .strip_prefix("ci-guardrails: ")?
        .strip_suffix(" s")?
        .rsplit_once(' ')?;
    (!name.is_empty()
        && !name.contains(' ')
        && !seconds.is_empty()
        && seconds.chars().all(|c| c.is_ascii_digit() || c == '.'))
    .then_some(name)
}

/// Make's `make: *** [...] Error N` wrapper line.
fn is_make_wrapper(line: &str) -> bool {
    line.starts_with("make: *** ")
        && line
            .rsplit_once(" Error ")
            .is_some_and(|(_, status)| status.parse::<u32>().is_ok())
}

/// `ci-guardrails-phase: <name> wall_seconds=<n> exit=<n>`.
fn is_phase_record(line: &str) -> bool {
    line.strip_prefix("ci-guardrails-phase: ")
        .and_then(|phase| phase.split_once(" wall_seconds="))
        .and_then(|(_, rest)| rest.split_once(" exit="))
        .is_some_and(|(seconds, exit)| {
            !seconds.is_empty()
                && seconds.chars().all(|c| c.is_ascii_digit())
                && exit.parse::<u32>().is_ok()
        })
}
